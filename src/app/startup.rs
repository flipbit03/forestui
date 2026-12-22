//! What happens once the terminal is up, and what is undone on the way out:
//! the first selection, the probes of `gh` and Claude, the plugin install, the
//! update check, and the tmux options this run borrowed.

use super::App;
use crate::event::{AppEvent, Severity};
use crate::services::{github, tmux};

impl App {
    /// Undo the global tmux state this run turned on.
    ///
    /// Called from the main loop's exit; a `SIGTERM` still skips it, which is
    /// the same gap every tmux command has and not one a signal handler can
    /// close (spawning a process from one is not async-signal-safe).
    pub fn release_tmux_options(&mut self) {
        // Every call from here on waits briefly: exit must not hang on a
        // tmux that stopped answering.
        crate::services::tmux_control::shutting_down();
        if std::mem::take(&mut self.focus_events_owned) {
            tmux::disable_focus_events();
        }
        self.agents_release();
    }

    /// Work kicked off once the terminal is up.
    pub fn on_start(&mut self) {
        // First: every tmux call below travels over this connection.
        self.agents_start();
        if let Some(name) = self.own_window_name.take() {
            tmux::rename_window(&name);
        }
        // The config files were read before there was a screen to say it on.
        let notices = [self.state.take_load_notice(), self.settings_notice.take()];
        for notice in notices.into_iter().flatten() {
            self.notify(notice, Severity::Warning);
        }
        if self.input_modes.focus {
            match tmux::ensure_focus_events() {
                tmux::FocusEvents::Ours => self.focus_events_owned = true,
                tmux::FocusEvents::AlreadyOn => {}
                tmux::FocusEvents::Unavailable => {
                    self.notify("Could not enable focus events", Severity::Warning);
                }
            }
        } else {
            // Declining the mode also means clearing one a killed run left on:
            // the flag exists for people whose prefix key it is eating.
            tmux::release_stranded_focus_events();
        }
        if self.state.selection == crate::models::Selection::None {
            if let Some(first) = self.state.repositories().first() {
                let id = first.id;
                self.state.select_repository(id);
            } else {
                let first = self.state.visible_workspaces().next().map(|w| w.id);
                if let Some(id) = first {
                    self.state.select_workspace(id);
                }
            }
            self.refresh_sidebar();
        }
        self.watch_start();
        self.reload_detail();
        self.scan_all_worktrees();
        self.scan_all_workspaces();
        self.load_gh_status();
        if self.self_update {
            self.check_for_update();
        }
        self.auto_install_plugin();
        self.probe_claude_cli();
    }

    /// Ask the installed Claude, once, whether it knows `--remote-control`.
    /// Until it answers, launches keep the flag; a definite no drops it from
    /// every later launch, and says so while the setting is on — otherwise the
    /// checkbox would read ticked over sessions that are not reachable.
    fn probe_claude_cli(&self) {
        let tx = self.tx.clone();
        let wanted = self.settings.remote_control;
        tokio::spawn(async move {
            let answer = crate::services::claude_cli::probe_remote_control().await;
            if wanted && answer == Some(false) {
                tx.notify(
                    "This Claude Code has no --remote-control; sessions start without \
                     Remote Control until Claude is updated",
                    Severity::Warning,
                );
            }
        });
    }

    /// Install or update the Claude integration by itself (issue #76) —
    /// unless the user uninstalled it, or this is a source build — and say
    /// once what was done. Off the loop like every other startup check: the
    /// status read hashes the installed files, and a slow home directory
    /// must not stall the first frame.
    fn auto_install_plugin(&self) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let outcome = tokio::task::spawn_blocking(move || {
                let outcome = crate::services::claude_plugin::auto_install();
                let jq = crate::services::claude_plugin::jq_available();
                (outcome, jq)
            })
            .await;
            match outcome {
                Ok((Ok(Some(done)), jq)) => {
                    tx.notify(done, Severity::Information);
                    if !jq {
                        tx.notify(
                            "The Claude integration needs `jq`, which is not on PATH — \
                             agent status and tab names stay off until it is installed",
                            Severity::Warning,
                        );
                    }
                }
                Ok((Err(error), _)) => tx.notify(
                    format!("Could not install the Claude integration: {error}"),
                    Severity::Error,
                ),
                _ => {}
            }
        });
    }

    /// Keep the binary current: checked on every launch.
    ///
    /// Deliberately fire-and-forget on a background task: the UI is already up
    /// by the time this runs, so a slow or unreachable GitHub costs nothing but
    /// a title that never changes. Being offline stays silent — it is the
    /// common case and not the user's problem to solve mid-session — but a
    /// *persistent* install failure (an unwritable install dir) is theirs to
    /// fix and surfaces once per launch.
    fn check_for_update(&self) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let status = crate::version_check::update_if_stale().await;
            tx.send(AppEvent::UpdateChecked(status));
        });
    }

    /// Fold the update check's verdict. A failure is a toast; a newer version
    /// marks the title bar for the rest of the run rather than
    /// raising a toast: a toast times out while the user is looking at
    /// something else, and "restart to update" stays true until they do.
    pub(super) fn apply_update_status(&mut self, status: crate::version_check::UpdateStatus) {
        if let Some((message, severity)) = status.notification() {
            self.notify(message, severity);
        }
        if status.title_suffix(false).is_some() {
            self.pending_update = Some(status);
        }
    }

    fn load_gh_status(&self) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let (status, username) = github::get_auth_status().await;
            tx.send(AppEvent::GhStatus(status, username));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::NOTIFICATION_TTL;
    use crate::app::Notification;
    use crate::app::test_support::{app_with_fixture, key};
    use crate::models::Settings;
    use ratatui::crossterm::event::KeyCode;
    use std::time::Duration;
    use std::time::Instant;

    /// The regression that made themes non-sticky: startup activated the
    /// legacy `theme` field (always "system") instead of `theme_name`, so a
    /// saved theme applied in-session and silently reset on every launch.
    #[tokio::test]
    async fn startup_activates_the_saved_theme() {
        let _guard = crate::theme::test_lock();
        let (_dir, _app) = crate::app::test_support::app_with_settings(Settings {
            theme_name: "nord".into(),
            ..Settings::default()
        });
        assert_eq!(
            crate::theme::active().slug,
            "nord",
            "the saved theme must be active before the first frame"
        );
        // The guard restores the pre-test theme on drop.
    }

    /// A newer version marks the title, not a toast, and the mark is sticky:
    /// ticks that expire every toast on screen leave it exactly where it was,
    /// because the process stays the old build until it restarts.
    #[tokio::test]
    async fn a_finished_update_marks_the_title_until_restart() {
        use crate::version_check::UpdateStatus;

        let (_dir, mut app) = app_with_fixture();
        assert_eq!(app.title_suffix(false), None, "nothing pending at launch");
        app.redraw = false;

        app.handle_event(AppEvent::UpdateChecked(UpdateStatus::Installed(
            "9.9.9".into(),
        )));
        assert!(app.redraw, "the title changed, so the frame must repaint");
        assert!(
            app.notifications.is_empty(),
            "the title carries the news; a toast on top is noise"
        );
        assert_eq!(
            app.title_suffix(false).as_deref(),
            Some("(v9.9.9 ready — restart to update)")
        );

        // Well past any toast's lifetime, with other traffic in between.
        app.notifications.push(Notification {
            text: "old".into(),
            severity: Severity::Information,
            created: Instant::now() - NOTIFICATION_TTL - Duration::from_secs(1),
        });
        for _ in 0..50 {
            app.handle_event(AppEvent::Tick);
        }
        app.handle_key(key(KeyCode::Down));
        assert!(app.notifications.is_empty());
        assert_eq!(
            app.title_suffix(false).as_deref(),
            Some("(v9.9.9 ready — restart to update)"),
            "the mark outlived nothing but the toasts should"
        );
    }

    /// Only outcomes that leave a newer build to run mark the title. A failed
    /// install is a toast with its reason, and silence changes nothing.
    #[tokio::test]
    async fn only_a_newer_build_marks_the_title() {
        use crate::version_check::UpdateStatus;

        let (_dir, mut app) = app_with_fixture();
        app.handle_event(AppEvent::UpdateChecked(UpdateStatus::Silent));
        assert_eq!(app.title_suffix(false), None);
        assert!(app.notifications.is_empty());

        app.handle_event(AppEvent::UpdateChecked(UpdateStatus::InstallFailed {
            version: "9.9.9".into(),
            reason: "permission denied".into(),
        }));
        assert_eq!(app.title_suffix(false), None);
        assert_eq!(app.notifications.len(), 1);
        assert_eq!(app.notifications[0].severity, Severity::Error);
        assert!(app.notifications[0].text.contains("permission denied"));

        let (_dir, mut app) = app_with_fixture();
        app.handle_event(AppEvent::UpdateChecked(UpdateStatus::Available(
            "9.9.9".into(),
        )));
        assert_eq!(
            app.title_suffix(false).as_deref(),
            Some("(v9.9.9 available — cargo install forestui)")
        );
        assert!(app.notifications.is_empty());
    }
}
