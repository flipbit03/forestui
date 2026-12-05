//! The one tmux control-mode connection everything after startup goes through.
//!
//! forestui used to start a fresh `tmux` process for every call. That is
//! fine for things the user does, but the agent status follows the tmux
//! server continuously — it must hear the moment you switch windows, and it
//! redraws spinners several times a second — and a process per call, or
//! polling, is the wrong tool for that. Control mode (`tmux -C`) is the right
//! one: tmux pushes events over one pipe, and the same pipe takes commands
//! with no process per call. So every tmux call forestui makes once it is
//! inside tmux travels here; only the bootstrap in `cli.rs`, which runs before
//! any session exists, still starts `tmux` itself.
//!
//! The protocol, as tmux 3.4 speaks it over a pipe:
//!
//! - Every command's reply is framed by `%begin <time> <n> <flags>` and
//!   `%end`/`%error` with the same numbers. Flags `1` marks a reply to a
//!   command this client sent; the block tmux emits for the attach itself
//!   carries `0`. Replies come back in the order commands were sent, so a
//!   queue of waiting callers matches them up. One command per line: a line
//!   holding `a ; b` produces *two* blocks and would desynchronise the queue.
//! - Anything outside a block that starts with `%` is a notification.
//!
//! The client attaches with `no-output` (pane output would stream every
//! Claude window's bytes through us) and `ignore-size` (a control client must
//! never shrink the user's windows). It shows up in `list-clients` with
//! `#{client_control_mode}` set, which is how forestui's own client logic
//! leaves it out.
//!
//! A connection can end while forestui keeps running — `tmux attach -d`
//! detaches every other client, control clients included, and a grouped
//! session can close under it. The owner reconnects; until it has, calls
//! answer `None`, exactly as a failed `tmux` process did, and the caller's
//! existing failure path reports it.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

/// A tmux event forestui acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// A session's current window changed.
    WindowChanged { session: String, window: String },
    /// A window closed.
    WindowClosed { window: String },
    /// Windows were added or renamed — the live scan's picture is stale.
    WindowsChanged,
    /// Sessions or clients came or went — who is looking at what is stale.
    ClientsChanged,
    /// A format subscribed with `refresh-client -B` changed value.
    Subscription { name: String, value: String },
    /// The connection with this generation ended.
    Exited { generation: u64 },
}

type Reply = Result<Vec<String>, String>;
type Waiter = Option<mpsc::Sender<Reply>>;

/// How long an ordinary call waits for its reply. tmux answers in
/// milliseconds; this only bounds a server that has stopped reading.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// One live connection.
pub struct Control {
    inner: Mutex<Inner>,
    pending: Arc<Mutex<VecDeque<Waiter>>>,
}

struct Inner {
    stdin: ChildStdin,
    child: Child,
}

fn current_cell() -> &'static RwLock<Option<Arc<Control>>> {
    static CURRENT: OnceLock<RwLock<Option<Arc<Control>>>> = OnceLock::new();
    CURRENT.get_or_init(|| RwLock::new(None))
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Attach a control client to the session `target` lives in — a pane id
/// works, and is what lets a reconnect land wherever forestui's own window
/// is *now*. Replaces any previous connection. Events are handed to
/// `on_notice` from the reader thread. Returns the new generation, or `None`
/// when tmux could not be started.
pub fn connect(target: &str, on_notice: impl Fn(Notice) + Send + 'static) -> Option<u64> {
    // The same gate as every other tmux call: a test must never reach the
    // developer's real tmux server.
    if cfg!(test) {
        return None;
    }
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let control = Control::start(target, generation, on_notice)?;
    if let Ok(mut current) = current_cell().write() {
        *current = Some(control);
    }
    Some(generation)
}

/// Drop the connection with this generation, if it is still the current one.
/// A late exit from a connection already replaced must not take down its
/// successor.
pub fn forget(generation: u64) {
    if GENERATION.load(Ordering::SeqCst) == generation
        && let Ok(mut current) = current_cell().write()
    {
        *current = None;
    }
}

/// Whether a connection is up.
pub fn connected() -> bool {
    current().is_some()
}

fn current() -> Option<Arc<Control>> {
    current_cell().read().ok().and_then(|c| c.clone())
}

/// Run one tmux command and wait for its output, joined the way a `tmux`
/// process would have printed it. `None` when there is no connection or tmux
/// reported an error — the same answer a failed process gave.
pub fn run(args: &[&str]) -> Option<String> {
    run_within(args, REPLY_TIMEOUT)
}

/// [`run`] with an explicit wait, for the exit path, which must not hang on
/// a server that stopped answering.
pub fn run_within(args: &[&str], timeout: Duration) -> Option<String> {
    let control = current()?;
    let lines = control.query(&command_line(args), timeout).ok()?;
    Some(join_output(&lines))
}

/// Run one tmux command without waiting for its reply. For the steady
/// stream of icon and spinner updates, where nobody needs the answer and
/// waiting would only slow the loop.
pub fn send(args: &[&str]) {
    if let Some(control) = current() {
        control.write(&command_line(args), None);
    }
}

/// The command as one line of tmux's command language, every word quoted.
pub fn command_line(args: &[&str]) -> String {
    args.iter()
        .map(|arg| quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Output lines as a `tmux` process would have printed them.
fn join_output(lines: &[String]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    out
}

impl Control {
    fn start(
        target: &str,
        generation: u64,
        on_notice: impl Fn(Notice) + Send + 'static,
    ) -> Option<Arc<Control>> {
        let mut child = Command::new("tmux")
            .args([
                "-C",
                "attach-session",
                "-f",
                "no-output,ignore-size",
                "-t",
                target,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let pending: Arc<Mutex<VecDeque<Waiter>>> = Arc::default();
        let reader_pending = pending.clone();
        std::thread::spawn(move || {
            let mut parser = Parser::default();
            let mut reader = BufReader::new(stdout);
            let mut raw = Vec::new();
            loop {
                raw.clear();
                match reader.read_until(b'\n', &mut raw) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = String::from_utf8_lossy(&raw);
                let line = line.strip_suffix('\n').unwrap_or(&line);
                let line = line.strip_suffix('\r').unwrap_or(line);
                match parser.feed(line) {
                    Some(Parsed::Reply(reply)) => {
                        let waiter = reader_pending.lock().ok().and_then(|mut q| q.pop_front());
                        if let Some(Some(waiter)) = waiter {
                            let _ = waiter.send(reply);
                        }
                    }
                    // `%exit` is followed by end of output; the one exit
                    // notice is sent below, after the waiters are released.
                    Some(Parsed::Exit) => {}
                    Some(Parsed::Notice(notice)) => on_notice(notice),
                    None => {}
                }
            }
            // Whoever is still waiting gets an answer rather than a hang.
            if let Ok(mut queue) = reader_pending.lock() {
                for waiter in queue.drain(..).flatten() {
                    let _ = waiter.send(Err("tmux control client ended".into()));
                }
            }
            on_notice(Notice::Exited { generation });
        });
        Some(Arc::new(Control {
            inner: Mutex::new(Inner { stdin, child }),
            pending,
        }))
    }

    fn query(&self, command: &str, timeout: Duration) -> Reply {
        let (tx, rx) = mpsc::channel();
        self.write(command, Some(tx));
        rx.recv_timeout(timeout)
            .unwrap_or_else(|_| Err("tmux did not answer".into()))
    }

    fn write(&self, command: &str, waiter: Waiter) {
        // A newline would end the command early and split it in two, which
        // desynchronises every later reply. Window names and session titles
        // reach here, so this is enforced rather than assumed.
        let command: String = command
            .chars()
            .filter(|c| *c != '\n' && *c != '\r')
            .collect();
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        // Queue and write under one lock, so the queue's order is the pipe's.
        let Ok(mut queue) = self.pending.lock() else {
            return;
        };
        if writeln!(inner.stdin, "{command}").is_ok() && inner.stdin.flush().is_ok() {
            queue.push_back(waiter);
        } else if let Some(waiter) = waiter {
            let _ = waiter.send(Err("tmux control client is gone".into()));
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.lock() {
            let _ = inner.child.kill();
            let _ = inner.child.wait();
        }
    }
}

/// Quote a value as one tmux command-language word. Single quotes are wholly
/// literal in tmux — no `$` expansion, no escapes, `;` and `#` are plain
/// text — so the only character needing care is the quote itself, which
/// closes the string, is given in double quotes, and reopens it:
/// `it's` → `'it'"'"'s'`.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// Undo the one escape `show-options` and `display -p '#{option}'` apply to
/// an option's value on output: `$` comes back as `\$`. Without this, copying
/// a format through tmux would add a backslash on every round trip.
pub fn unescape_option(value: &str) -> String {
    value.replace("\\$", "$")
}

#[derive(Debug, PartialEq)]
enum Parsed {
    Reply(Reply),
    Notice(Notice),
    Exit,
}

/// The line protocol, apart from any pipe, so it can be tested.
#[derive(Debug, Default)]
struct Parser {
    /// Inside a reply block: whether it answers our own command, and the
    /// lines so far.
    block: Option<(bool, Vec<String>)>,
}

impl Parser {
    fn feed(&mut self, line: &str) -> Option<Parsed> {
        if let Some((ours, lines)) = &mut self.block {
            let end = line.starts_with("%end ");
            if end || line.starts_with("%error ") {
                let ours = *ours;
                let lines = std::mem::take(lines);
                self.block = None;
                if !ours {
                    return None;
                }
                return Some(Parsed::Reply(if end {
                    Ok(lines)
                } else {
                    Err(lines.join("\n"))
                }));
            }
            lines.push(line.to_string());
            return None;
        }
        if let Some(rest) = line.strip_prefix("%begin ") {
            let ours = rest.split(' ').nth(2) == Some("1");
            self.block = Some((ours, Vec::new()));
            return None;
        }
        if line == "%exit" || line.starts_with("%exit ") {
            return Some(Parsed::Exit);
        }
        notice(line).map(Parsed::Notice)
    }
}

fn notice(line: &str) -> Option<Notice> {
    let mut words = line.split(' ');
    match words.next()? {
        "%session-window-changed" => Some(Notice::WindowChanged {
            session: words.next()?.to_string(),
            window: words.next()?.to_string(),
        }),
        "%window-close" | "%unlinked-window-close" => Some(Notice::WindowClosed {
            window: words.next()?.to_string(),
        }),
        "%window-add" | "%unlinked-window-add" | "%window-renamed" => Some(Notice::WindowsChanged),
        "%sessions-changed"
        | "%session-changed"
        | "%client-session-changed"
        | "%client-detached" => Some(Notice::ClientsChanged),
        // `%subscription-changed <name> $s @w <index> %p ... : <value>` — the
        // value is everything after the first ` : `, spaces and all.
        "%subscription-changed" => {
            let name = words.next()?.to_string();
            let (_, value) = line.split_once(" : ")?;
            Some(Notice::Subscription {
                name,
                value: value.to_string(),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(parser: &mut Parser, text: &str) -> Vec<Parsed> {
        text.lines().filter_map(|line| parser.feed(line)).collect()
    }

    /// A transcript captured from tmux 3.4: the attach block (flags 0) is
    /// skipped, our replies come back framed, errors are errors, and
    /// notifications between blocks are recognised.
    #[test]
    fn the_protocol_parses_as_tmux_speaks_it() {
        let mut parser = Parser::default();
        let parsed = feed_all(
            &mut parser,
            "%begin 1796507737 340 0\n\
             %end 1796507737 340 0\n\
             %session-changed $0 s1\n\
             %begin 1796507738 344 1\n\
             0 $0 /dev/pts/5\n\
             1 $0 client-3210216\n\
             %end 1796507738 344 1\n\
             %begin 1796507739 348 1\n\
             parse error: unknown command: bogus-command\n\
             %error 1796507739 348 1\n\
             %session-window-changed $1 @1\n\
             %window-renamed @1 w2renamed\n\
             %unlinked-window-close @1\n\
             %window-close @0\n\
             %subscription-changed wsf $0 @0 0 %0 :  #I:#W changed \n\
             %output %1 noise\n\
             %exit\n",
        );
        assert_eq!(
            parsed,
            vec![
                Parsed::Notice(Notice::ClientsChanged),
                Parsed::Reply(Ok(vec![
                    "0 $0 /dev/pts/5".into(),
                    "1 $0 client-3210216".into()
                ])),
                Parsed::Reply(Err("parse error: unknown command: bogus-command".into())),
                Parsed::Notice(Notice::WindowChanged {
                    session: "$1".into(),
                    window: "@1".into()
                }),
                Parsed::Notice(Notice::WindowsChanged),
                Parsed::Notice(Notice::WindowClosed {
                    window: "@1".into()
                }),
                Parsed::Notice(Notice::WindowClosed {
                    window: "@0".into()
                }),
                Parsed::Notice(Notice::Subscription {
                    name: "wsf".into(),
                    value: " #I:#W changed ".into()
                }),
                Parsed::Exit,
            ]
        );
    }

    /// A reply line that looks like a notification is still reply data:
    /// inside a block nothing is interpreted until its end.
    #[test]
    fn reply_lines_are_never_notifications() {
        let mut parser = Parser::default();
        let parsed = feed_all(
            &mut parser,
            "%begin 1 2 1\n%window-close @9\n\n%end 1 2 1\n",
        );
        assert_eq!(
            parsed,
            vec![Parsed::Reply(Ok(vec![
                "%window-close @9".into(),
                String::new()
            ]))]
        );
    }

    #[test]
    fn quoting_survives_quotes_dollars_and_semicolons() {
        assert_eq!(quote("plain"), "'plain'");
        assert_eq!(quote("it's"), "'it'\"'\"'s'");
        assert_eq!(quote("$HOME ; #{x}"), "'$HOME ; #{x}'");
        assert_eq!(quote(""), "''");
        assert_eq!(
            command_line(&["set-option", "-w", "-t", "@1", "@x", "a b"]),
            "'set-option' '-w' '-t' '@1' '@x' 'a b'"
        );
    }

    #[test]
    fn output_joins_like_a_process_printed_it() {
        assert_eq!(join_output(&[]), "");
        assert_eq!(join_output(&["a".into(), "b".into()]), "a\nb\n");
        assert_eq!(unescape_option(" #I:#W \\$X "), " #I:#W $X ");
    }

    /// Under test there is never a connection, so every call answers as tmux
    /// being unreachable — the gate that keeps tests off the real server.
    #[test]
    fn tests_never_connect() {
        assert_eq!(connect("%0", |_| {}), None);
        assert!(!connected());
        assert_eq!(run(&["list-sessions"]), None);
    }
}
