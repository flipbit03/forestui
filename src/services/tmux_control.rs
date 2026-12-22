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
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
    /// A format subscribed with `refresh-client -B` changed value. `pane`
    /// is the pane it was evaluated on (`-` for a session-wide one).
    Subscription {
        name: String,
        pane: String,
        value: String,
    },
    /// The connection with this generation ended.
    Exited { generation: u64 },
}

/// A reply as tmux words it: the output, or its error message.
type Reply = Result<Vec<String>, String>;
/// Takes a command's reply. Runs on the reader thread, so it may not wait.
type Waiter = Option<Box<dyn FnOnce(Result<Vec<String>, Failure>) + Send>>;

/// Why a command has no output to give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// It did nothing: tmux reported an error, or could not be reached.
    Refused,
    /// It was sent and nothing came back in time. tmux may have done it, or
    /// may still.
    NoAnswer,
}

/// How long an ordinary call waits for its reply. tmux answers in
/// milliseconds; this only bounds a server that has stopped reading.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// The same bound once forestui is on its way out: exit must not hang on a
/// server that stopped answering.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// The oldest tmux whose control mode has everything this needs:
/// `attach-session -f` and `refresh-client -B` both arrived in 3.2.
const MIN_TMUX: (u32, u32) = (3, 2);

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
/// Set when the tmux on `PATH` is older than [`MIN_TMUX`]: every call then
/// starts its own `tmux` process, exactly as forestui did before control
/// mode, so an old tmux still gets a working forestui (without agent status).
static LEGACY: AtomicBool = AtomicBool::new(false);
/// The pid of the current connection's `tmux -C` client — how forestui tells
/// its own control client from somebody else's (iTerm2's `tmux -CC` is a
/// control client too, and a person is looking at it).
static OWN_CLIENT_PID: AtomicU32 = AtomicU32::new(0);

/// One live connection.
pub struct Control {
    child: Child,
    /// Commands for the thread that writes them, one line each. A tmux that
    /// stopped reading fills the pipe, and a write to it then blocks for as
    /// long as that lasts — which must be nobody's problem but that thread's.
    commands: mpsc::Sender<String>,
    pending: Arc<Mutex<VecDeque<Waiter>>>,
    /// Set by the reader once tmux's output ended, under the `pending` lock:
    /// a command written after that would wait out its whole timeout for a
    /// reply nobody will ever deliver.
    dead: Arc<AtomicBool>,
}

fn current_cell() -> &'static RwLock<Option<Arc<Control>>> {
    static CURRENT: OnceLock<RwLock<Option<Arc<Control>>>> = OnceLock::new();
    CURRENT.get_or_init(|| RwLock::new(None))
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Whether the tmux on `PATH` is too old for control mode, in which case every
/// call runs its own process and there is no connection to make.
pub fn legacy() -> bool {
    LEGACY.load(Ordering::SeqCst)
}

/// Decide once, at startup, whether this tmux can carry the connection.
/// Returns the version string when it cannot.
pub fn check_version() -> Option<String> {
    if cfg!(test) {
        return None;
    }
    // The running server's version is what matters, not the client binary on
    // PATH; `-V` is the fallback for a server that will not answer.
    let ask = |args: &[&str]| -> Option<String> {
        let output = Command::new("tmux").args(args).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (output.status.success() && !text.is_empty()).then_some(text)
    };
    // A server too old to know `#{version}` prints no number at all; that
    // must fall through to `-V`, not read as "unknown, assume current".
    let version = ask(&["display-message", "-p", "tmux #{version}"])
        .filter(|text| parse_version(text).is_some())
        .or_else(|| ask(&["-V"]))?;
    match parse_version(&version) {
        Some(found) if found < MIN_TMUX => {
            LEGACY.store(true, Ordering::SeqCst);
            Some(version)
        }
        // Unparseable (`tmux next-3.5`, a distro suffix): assume a current
        // build rather than giving up the connection.
        _ => None,
    }
}

/// `tmux 3.4` → `(3, 4)`; `tmux 3.3a` → `(3, 3)`; `tmux next-3.5` → `(3, 5)`.
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let number = text.rsplit([' ', '-']).next()?;
    let mut parts = number.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor: String = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some((major, minor.parse().ok()?))
}

/// The pid of forestui's own control client, `0` when there is none.
pub fn own_client_pid() -> u32 {
    OWN_CLIENT_PID.load(Ordering::SeqCst)
}

/// From here on, every call waits at most [`SHUTDOWN_TIMEOUT`].
pub fn shutting_down() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
}

/// Attach a control client to the session forestui's own pane (`pane`) is
/// in *now* — which is what lets a reconnect follow the window wherever it
/// went. Replaces any previous connection. Events are handed to `on_notice`
/// from the reader thread. Returns the new generation, or `None` when tmux
/// could not be started.
pub fn connect(pane: &str, on_notice: impl Fn(Notice) + Send + 'static) -> Option<u64> {
    // The same gate as every other tmux call: a test must never reach the
    // developer's real tmux server.
    if cfg!(test) || legacy() {
        return None;
    }
    let target = attach_target(pane)?;
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let control = Control::start(&target, generation, on_notice)?;
    if let Ok(mut current) = current_cell().write() {
        *current = Some(control);
    }
    Some(generation)
}

/// The session to attach to, as a session id. Never the pane itself: an
/// attach targeting a pane also makes that pane's window the session's
/// current one, so every reconnect would yank the user's terminal over to
/// forestui's window. In a session group the group's own base session is
/// preferred — it is the one `destroy-unattached keep-last` spares, so a
/// control client parked on it cannot keep a closed terminal's session alive.
/// Resolved with one-off processes: there is no connection yet to ask.
fn attach_target(pane: &str) -> Option<String> {
    let ask = |args: &[&str]| -> Option<String> {
        let output = Command::new("tmux").args(args).output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).to_string())
    };
    let own = ask(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{session_id}\t#{session_group}",
    ])?;
    let (session, group) = own
        .trim_end()
        .split_once('\t')
        .unwrap_or((own.trim_end(), ""));
    if session.is_empty() {
        return None;
    }
    // The group keeps its name after its base session is renamed or killed,
    // so the base must also still *be in* the group — not merely share the
    // name with some unrelated session.
    if !group.is_empty()
        && let Some(sessions) = ask(&[
            "list-sessions",
            "-F",
            "#{session_id}\t#{session_name}\t#{session_group}",
        ])
        && let Some(base) = sessions.lines().find_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let (id, name, in_group) = (parts.next()?, parts.next()?, parts.next()?);
            (name == group && in_group == group).then(|| id.to_string())
        })
    {
        return Some(base);
    }
    Some(session.to_string())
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

/// Whether the current connection has already ended. Its [`Notice::Exited`]
/// may have come before anyone knew its generation.
pub fn ended() -> bool {
    current().is_some_and(|control| control.dead.load(Ordering::SeqCst))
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
    ask_within(args, timeout).ok()
}

/// [`run`], saying why there is no output.
pub fn ask(args: &[&str]) -> Result<String, Failure> {
    ask_within(args, REPLY_TIMEOUT)
}

/// [`ask`], for a command whose reply matters however late it comes: once this
/// has returned [`Failure::NoAnswer`], `late` is given the reply, or
/// `NoAnswer` again if the connection ends without one. It runs before any
/// later command's reply is handed out, so what it sends reaches tmux ahead of
/// whatever is asked next.
pub fn ask_or_later(
    args: &[&str],
    late: impl FnOnce(Result<String, Failure>) + Send + 'static,
) -> Result<String, Failure> {
    if legacy() {
        return run_process(args).ok_or(Failure::Refused);
    }
    let control = current().ok_or(Failure::Refused)?;
    let lines = control.query_or_later(&command_line(args), reply_timeout(), move |reply| {
        late(reply.map(|lines| join_output(&lines)))
    })?;
    Ok(join_output(&lines))
}

/// Run one tmux command whose reply says nothing anyone acts on. What is asked
/// next still finds it done: tmux takes a connection's commands in order.
pub fn tell(args: &[&str]) {
    if legacy() {
        run_process(args);
    } else {
        send(args);
    }
}

fn reply_timeout() -> Duration {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        SHUTDOWN_TIMEOUT
    } else {
        REPLY_TIMEOUT
    }
}

fn ask_within(args: &[&str], timeout: Duration) -> Result<String, Failure> {
    if legacy() {
        return run_process(args).ok_or(Failure::Refused);
    }
    let control = current().ok_or(Failure::Refused)?;
    let lines = control.query(&command_line(args), timeout.min(reply_timeout()))?;
    Ok(join_output(&lines))
}

/// Run one tmux command without waiting for its reply. For the steady
/// stream of icon and spinner updates, where nobody needs the answer and
/// waiting would only slow the loop.
pub fn send(args: &[&str]) {
    if legacy() {
        // Nothing streams to an old tmux: agent status is off there.
        return;
    }
    if let Some(control) = current() {
        control.write(&command_line(args), None);
    }
}

/// One `tmux` process per call — the pre-control-mode behaviour, kept for a
/// tmux too old for the connection.
fn run_process(args: &[&str]) -> Option<String> {
    if cfg!(test) {
        return None;
    }
    let output = Command::new("tmux").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).to_string())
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
        // `-E`: an attach otherwise copies this process's environment into
        // the session (`update-environment`). forestui's environment is
        // whatever it started with, so a reconnect after the user's
        // `tmux attach -d` over a fresh SSH connection would put back the
        // dead `SSH_AUTH_SOCK` and `DISPLAY` for every window opened after.
        let mut child = Command::new("tmux")
            .args([
                "-C",
                "attach-session",
                "-E",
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
        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        OWN_CLIENT_PID.store(child.id(), Ordering::SeqCst);
        let pending: Arc<Mutex<VecDeque<Waiter>>> = Arc::default();
        let reader_pending = pending.clone();
        let dead = Arc::new(AtomicBool::new(false));
        let reader_dead = dead.clone();
        let (commands, queued) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for command in queued {
                // A broken pipe is a tmux that is gone: the reader sees its
                // output end and releases whoever is waiting.
                if writeln!(stdin, "{command}").is_err() || stdin.flush().is_err() {
                    break;
                }
            }
        });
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
                            waiter(reply.map_err(|_| Failure::Refused));
                        }
                    }
                    // `%exit` is followed by end of output; the one exit
                    // notice is sent below, after the waiters are released.
                    Some(Parsed::Exit) => {}
                    Some(Parsed::Notice(notice)) => on_notice(notice),
                    None => {}
                }
            }
            // Whoever is still waiting gets an answer rather than a hang —
            // and nobody may queue behind them: `dead` is set under the
            // same lock `write` checks it under.
            let waiting: Vec<Waiter> = match reader_pending.lock() {
                Ok(mut queue) => {
                    reader_dead.store(true, Ordering::SeqCst);
                    queue.drain(..).collect()
                }
                Err(_) => Vec::new(),
            };
            for waiter in waiting.into_iter().flatten() {
                waiter(Err(Failure::NoAnswer));
            }
            on_notice(Notice::Exited { generation });
        });
        Some(Arc::new(Control {
            child,
            commands,
            pending,
            dead,
        }))
    }

    fn query(&self, command: &str, timeout: Duration) -> Result<Vec<String>, Failure> {
        let (tx, rx) = mpsc::channel();
        let waiter = move |reply| {
            let _ = tx.send(reply);
        };
        self.write(command, Some(Box::new(waiter)));
        rx.recv_timeout(timeout).unwrap_or(Err(Failure::NoAnswer))
    }

    fn query_or_later(
        &self,
        command: &str,
        timeout: Duration,
        late: impl FnOnce(Result<Vec<String>, Failure>) + Send + 'static,
    ) -> Result<Vec<String>, Failure> {
        let (waiter, handover) = Handover::new();
        self.write(command, Some(waiter));
        handover.wait(timeout, late)
    }

    fn write(&self, command: &str, waiter: Waiter) {
        // A newline would end the command early and split it in two, which
        // desynchronises every later reply. Window names and session titles
        // reach here, so this is enforced rather than assumed.
        let command: String = command
            .chars()
            .filter(|c| *c != '\n' && *c != '\r')
            .collect();
        // Both queues under one lock, so the replies' order is the pipe's.
        let Ok(mut queue) = self.pending.lock() else {
            return;
        };
        if self.dead.load(Ordering::SeqCst) {
            drop(queue);
            if let Some(waiter) = waiter {
                waiter(Err(Failure::Refused));
            }
            return;
        }
        queue.push_back(waiter);
        let _ = self.commands.send(command);
    }
}

type LateReply = Box<dyn FnOnce(Result<Vec<String>, Failure>) + Send>;

/// One reply, for whoever waits for it or, once they gave up, for what they
/// left behind. Exactly one of the two gets it.
struct Handover {
    replies: mpsc::Receiver<Result<Vec<String>, Failure>>,
    late: Arc<Mutex<Option<LateReply>>>,
}

impl Handover {
    fn new() -> (LateReply, Self) {
        let (tx, replies) = mpsc::channel();
        let late: Arc<Mutex<Option<LateReply>>> = Arc::default();
        let slot = late.clone();
        let deliver = move |reply| {
            let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
            match slot.take() {
                Some(late) => {
                    drop(slot);
                    late(reply);
                }
                None => {
                    let _ = tx.send(reply);
                }
            }
        };
        (Box::new(deliver), Self { replies, late })
    }

    fn wait(
        self,
        timeout: Duration,
        late: impl FnOnce(Result<Vec<String>, Failure>) + Send + 'static,
    ) -> Result<Vec<String>, Failure> {
        if let Ok(reply) = self.replies.recv_timeout(timeout) {
            return self.settled(reply, late);
        }
        let mut slot = self.late.lock().unwrap_or_else(|e| e.into_inner());
        // It may have come between the timeout and the lock.
        match self.replies.try_recv() {
            Ok(reply) => {
                drop(slot);
                self.settled(reply, late)
            }
            Err(_) => {
                *slot = Some(Box::new(late));
                Err(Failure::NoAnswer)
            }
        }
    }

    /// A connection that ended is no answer now and brings none later.
    fn settled(
        &self,
        reply: Result<Vec<String>, Failure>,
        late: impl FnOnce(Result<Vec<String>, Failure>),
    ) -> Result<Vec<String>, Failure> {
        if reply == Err(Failure::NoAnswer) {
            late(Err(Failure::NoAnswer));
        }
        reply
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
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
    /// Inside a reply block: whether it answers our own command, the
    /// `<time> <number>` its `%begin` carried, and the lines so far.
    block: Option<(bool, String, Vec<String>)>,
}

impl Parser {
    fn feed(&mut self, line: &str) -> Option<Parsed> {
        if let Some((ours, tag, lines)) = &mut self.block {
            // tmux does not escape command output, and `capture-pane` returns
            // whatever a pane shows — a line reading `%end …` included. Only
            // the guard line carrying this block's own time and number ends
            // it; anything else is reply data.
            let end = guard(line, "%end ").is_some_and(|t| t == tag.as_str());
            let error = guard(line, "%error ").is_some_and(|t| t == tag.as_str());
            if end || error {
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
            let tag = guard(line, "%begin ").unwrap_or_default().to_string();
            self.block = Some((ours, tag, Vec::new()));
            return None;
        }
        if line == "%exit" || line.starts_with("%exit ") {
            return Some(Parsed::Exit);
        }
        notice(line).map(Parsed::Notice)
    }
}

/// The `<time> <number>` of a `%begin`/`%end`/`%error` guard line.
fn guard<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(prefix)?;
    let mut words = rest.splitn(3, ' ');
    let time = words.next()?;
    let number = words.next()?;
    Some(&rest[..time.len() + 1 + number.len()])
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
            let (head, value) = line.split_once(" : ")?;
            let pane = head
                .split_whitespace()
                .skip(2)
                .find(|word| word.starts_with('%'))
                .unwrap_or("-")
                .to_string();
            Some(Notice::Subscription {
                name,
                pane,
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
                    pane: "%0".into(),
                    value: " #I:#W changed ".into()
                }),
                Parsed::Exit,
            ]
        );
    }

    /// Pane text captured into a reply can contain guard-looking lines; only
    /// the block's own `%end` closes it, so replies stay matched to callers.
    #[test]
    fn only_the_matching_guard_ends_a_reply() {
        let mut parser = Parser::default();
        let parsed = feed_all(
            &mut parser,
            "%begin 100 7 1\n\
             %end 1 2 1\n\
             %begin 1 3 1\n\
             %error 9 9 1\n\
             %end 100 7 1\n\
             %begin 101 8 1\n\
             next\n\
             %end 101 8 1\n",
        );
        assert_eq!(
            parsed,
            vec![
                Parsed::Reply(Ok(vec![
                    "%end 1 2 1".into(),
                    "%begin 1 3 1".into(),
                    "%error 9 9 1".into()
                ])),
                Parsed::Reply(Ok(vec!["next".into()])),
            ]
        );
    }

    #[test]
    fn tmux_versions_parse() {
        assert_eq!(parse_version("tmux 3.4"), Some((3, 4)));
        assert_eq!(parse_version("tmux 3.3a"), Some((3, 3)));
        assert_eq!(parse_version("tmux 3.1c"), Some((3, 1)));
        assert_eq!(parse_version("tmux next-3.5"), Some((3, 5)));
        assert_eq!(parse_version("tmux 2.7"), Some((2, 7)));
        assert_eq!(parse_version("garbage"), None);
        assert!((3, 1) < MIN_TMUX && (3, 2) >= MIN_TMUX && (4, 0) > MIN_TMUX);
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

    /// A reply goes to whoever waits; once they gave up, to what they left
    /// behind; and to exactly one of them, however close it is.
    #[test]
    fn a_reply_is_handed_over_once() {
        let line = || Ok(vec!["@9".to_string()]);
        let (deliver, handover) = Handover::new();
        deliver(line());
        let got = handover.wait(Duration::from_secs(5), |_| panic!("it was in time"));
        assert_eq!(got, line());

        let (deliver, handover) = Handover::new();
        let (tx, late) = mpsc::channel();
        let got = handover.wait(Duration::ZERO, move |reply| tx.send(reply).unwrap());
        assert_eq!(got, Err(Failure::NoAnswer));
        assert!(late.try_recv().is_err());
        deliver(line());
        assert_eq!(late.recv().unwrap(), line());

        // The connection ended while someone still waited.
        let (deliver, handover) = Handover::new();
        let (tx, late) = mpsc::channel();
        deliver(Err(Failure::NoAnswer));
        let got = handover.wait(Duration::from_secs(5), move |reply| tx.send(reply).unwrap());
        assert_eq!(got, Err(Failure::NoAnswer));
        assert_eq!(late.recv().unwrap(), Err(Failure::NoAnswer));

        for _ in 0..500 {
            let (deliver, handover) = Handover::new();
            let (tx, late) = mpsc::channel();
            let reader = std::thread::spawn(move || deliver(Ok(Vec::new())));
            let got = handover.wait(Duration::from_micros(20), move |reply| {
                tx.send(reply).unwrap();
            });
            reader.join().unwrap();
            assert_eq!(got.is_ok(), late.try_recv().is_err(), "one of the two");
        }
    }
}
