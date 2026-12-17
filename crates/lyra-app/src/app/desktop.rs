//! Desktop integration: MPRIS2, MiniPlayer windowing, system tray, and notifications.

use std::time::Duration;

use lyra_core::Track;
use rune::{AppHandle, Tx, WindowHandle};

use super::{Lyra, Panel};
use crate::notify::{format_window_title, notice_for, should_notify, window_title_matches};
use crate::tray::TrayController;
use crate::ui::mini::MiniStyle;

impl Lyra {
    // ── MPRIS2 ──────────────────────────────────────────────────────────────

    pub fn start_mpris(&mut self, handle: AppHandle<Lyra>) {
        let cb = handle.clone();
        if let Err(e) = rune::task::spawn("mpris-init", move || {
            match lyra_mpris::Mpris::start(move |cmd| match cmd {
                lyra_mpris::Command::Raise => cb.open(),
                lyra_mpris::Command::Quit => cb.quit(),
                other => cb.update(move |s, _| s.handle_mpris(other)),
            }) {
                Ok(mpris) => handle.update_if(move |s, _| {
                    s.mpris = Some(mpris);
                    s.sync_mpris();
                    false
                }),
                Err(e) => log::warn!("MPRIS unavailable: {e}"),
            }
        }) {
            log::warn!("failed to spawn MPRIS startup: {e}");
        }
    }

    pub fn handle_mpris(&mut self, cmd: lyra_mpris::Command) {
        match cmd {
            lyra_mpris::Command::Play => {
                if !self.is_playing() {
                    self.toggle_play();
                }
            }
            lyra_mpris::Command::Pause => {
                if self.is_playing() {
                    self.toggle_play();
                }
            }
            lyra_mpris::Command::PlayPause => self.toggle_play(),
            lyra_mpris::Command::Stop => self.stop_playback(),
            lyra_mpris::Command::Next => self.next(),
            lyra_mpris::Command::Previous => self.prev(),
            lyra_mpris::Command::Seek(offset_us) => self.seek_by(offset_us as f64 / 1000.0),
            lyra_mpris::Command::SetPosition(pos) => self.seek_ms(pos.as_secs_f64() * 1000.0),
            lyra_mpris::Command::SetVolume(vol) => {
                self.set_volume(vol as f32);
                self.save_soon();
            }
            lyra_mpris::Command::Raise | lyra_mpris::Command::Quit => {}
        }
    }

    pub fn sync_mpris(&self) {
        let Some(mpris) = &self.mpris else { return };
        let mut status = self.status.clone();
        status.position =
            Duration::from_millis(self.progress.position_ms(self.clock).max(0.0) as u64);
        if status.duration.is_zero() {
            let dur = self.progress.duration_ms();
            if dur > 0.0 {
                status.duration = Duration::from_millis(dur as u64);
            }
        }
        if status.quality.is_none() {
            status.quality = self.quality.clone();
        }
        mpris.update(
            self.now.as_ref(),
            &status,
            f64::from(self.volume),
            self.queue.can_next(),
            self.queue.can_prev(),
        );
    }

    // ── MiniPlayer, notifications, window title & system tray ───────────────

    pub fn set_window_handle(&mut self, wh: WindowHandle) {
        if self.mini.active && self.mini.on_top {
            wh.set_always_on_top(true);
        }
        self.window_handle = Some(wh);
    }

    pub fn toggle_miniplayer(&mut self, tx: &mut Tx) {
        let next = !self.mini.active;
        self.set_miniplayer(next, tx);
    }

    pub fn set_miniplayer(&mut self, active: bool, tx: &mut Tx) {
        if self.mini.active == active {
            return;
        }
        self.mini.active = active;
        self.menu = None;
        if active {
            self.fullscreen = false;
            self.sidebar_overlay = false;
            self.panel = Panel::None;
            if tx.window_maximized() {
                tx.toggle_maximized();
            }
            tx.set_window_size_limits(Some(crate::ui::mini::MIN_SIZE), None);
            tx.resize_window(self.mini.target_size());
            if let Some(wh) = &self.window_handle {
                wh.set_always_on_top(self.mini.on_top);
            }
        } else {
            self.mini.panel = Panel::None;
            if let Some(wh) = &self.window_handle {
                wh.set_always_on_top(false);
            }
            tx.set_window_size_limits(Some((560.0, 520.0)), None);
            let scale = tx.scale().max(1.0);
            if let Some((x, y, w, h, maximized)) = self.window {
                let lw = (w as f32 / scale).max(560.0);
                let lh = (h as f32 / scale).max(520.0);
                tx.set_window_frame([x as f32 / scale, y as f32 / scale, lw, lh]);
                if maximized && !tx.window_maximized() {
                    tx.toggle_maximized();
                }
            } else {
                tx.resize_window((1440.0, 900.0));
            }
        }
        self.sync_tray();
        self.save_soon();
    }

    pub fn set_mini_style(&mut self, style: MiniStyle, tx: &mut Tx) {
        if self.mini.style == style {
            return;
        }
        self.mini.style = style;
        if self.mini.active {
            tx.resize_window(self.mini.target_size());
        }
        self.save_soon();
    }

    pub fn toggle_mini_on_top(&mut self) {
        self.mini.on_top = !self.mini.on_top;
        if self.mini.active
            && let Some(wh) = &self.window_handle
        {
            wh.set_always_on_top(self.mini.on_top);
        }
        self.save_soon();
    }

    pub fn toggle_mini_panel(&mut self, panel: Panel, tx: &mut Tx) {
        let next = if self.mini.panel == panel {
            Panel::None
        } else {
            panel
        };
        if self.mini.panel == next {
            return;
        }
        self.mini.panel = next;
        if self.mini.active {
            tx.resize_window(self.mini.target_size());
        }
    }

    pub fn start_tray(&mut self, handle: AppHandle<Lyra>) {
        let cb = handle.clone();
        if let Err(e) = rune::task::spawn("tray-init", move || {
            if let Some(tray) = TrayController::start(cb) {
                handle.update_if(move |s, _| {
                    s.tray = Some(tray);
                    s.sync_tray();
                    false
                });
            }
        }) {
            log::warn!("failed to spawn tray startup: {e}");
        }
    }

    pub fn sync_desktop(&mut self, tx: &mut Tx) {
        if !window_title_matches(&self.last_window_title, self.now.as_ref()) {
            let title = format_window_title(self.now.as_ref());
            self.last_window_title = title.clone();
            tx.set_title(title);
        }
        self.sync_tray();
        self.sync_keep_awake();
    }

    /// Holds automatic suspend off while a song plays. Runs once per frame from `poll`, after every
    /// state change of the turn, so a song ending and the next one starting keep one hold.
    /// Headless renders never take one.
    pub(super) fn sync_keep_awake(&mut self) {
        let want = !self.sync && crate::keep_awake::wants_awake(self.status.state);
        self.keep_awake.set(want);
    }

    pub(super) fn sync_tray(&mut self) {
        if self.tray.is_none() {
            return;
        }
        let playing = self.is_playing();
        let has_track = self.now.is_some();
        let can_next = self.queue.can_next();
        let miniplayer = self.mini.active;
        let title = self.now.as_ref().map_or("", |t| t.title.as_str());
        let artist = self.now.as_ref().map_or("", |t| t.artist.as_str());
        if let Some(tray) = self.tray.as_mut() {
            tray.sync_parts(title, artist, playing, has_track, can_next, miniplayer);
        }
    }

    pub(super) fn maybe_notify_track(&mut self, track: &Track) {
        if !should_notify(
            self.notifications,
            self.window_focused,
            self.sync,
            self.last_notified_track.as_deref(),
            track,
        ) {
            return;
        }
        self.last_notified_track = Some(track.id.clone());
        self.notifier.send(&self.be, notice_for(track));
    }
}

// ── Window frame ────────────────────────────────────────────────────────────

/// `RUNE_LINUX_FRAME` as Rune reads it: `0` keeps the desktop's titlebar, `1` draws Rune's frame,
/// anything else leaves the choice to the app.
fn forced_frame(value: Option<&str>) -> Option<bool> {
    match value {
        Some("0") => Some(false),
        Some("1") => Some(true),
        _ => None,
    }
}

fn has_desktop(desktop: Option<&str>, name: &str) -> bool {
    desktop.is_some_and(|d| {
        d.split(':')
            .any(|entry| entry.trim().eq_ignore_ascii_case(name))
    })
}

fn env_frame() -> Option<String> {
    std::env::var("RUNE_LINUX_FRAME").ok()
}

fn env_desktop() -> Option<String> {
    std::env::var("XDG_CURRENT_DESKTOP").ok()
}

/// Whether the system titlebar setting can do anything in this session: the desktop draws
/// titlebars itself (X11, or a Wayland compositor with server-side decorations such as KDE
/// Plasma) and `RUNE_LINUX_FRAME` does not already decide the frame. GNOME on Wayland draws
/// none, so Lyra always draws its own window buttons there.
pub fn titlebar_choice_available() -> bool {
    titlebar_choice_for(
        env_frame().as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty()),
        env_desktop().as_deref(),
    )
}

fn titlebar_choice_for(forced: Option<&str>, wayland: bool, desktop: Option<&str>) -> bool {
    forced_frame(forced).is_none() && !(wayland && has_desktop(desktop, "gnome"))
}

/// Whether Lyra draws KDE Breeze window buttons in its top bar in place of Rune's round ones:
/// on KDE Plasma, when Lyra draws its own frame (Settings, or `RUNE_LINUX_FRAME=1`).
pub fn breeze_caption(system_titlebar: bool) -> bool {
    breeze_caption_for(
        env_frame().as_deref(),
        env_desktop().as_deref(),
        system_titlebar,
    )
}

fn breeze_caption_for(forced: Option<&str>, desktop: Option<&str>, system_titlebar: bool) -> bool {
    has_desktop(desktop, "kde") && forced_frame(forced).unwrap_or(!system_titlebar)
}

#[cfg(test)]
mod frame_tests {
    use super::{breeze_caption_for, titlebar_choice_for};

    #[test]
    fn titlebar_choice_follows_the_desktop() {
        assert!(titlebar_choice_for(None, true, Some("KDE")));
        assert!(titlebar_choice_for(None, false, Some("ubuntu:GNOME")));
        assert!(!titlebar_choice_for(None, true, Some("ubuntu:GNOME")));
        assert!(!titlebar_choice_for(Some("0"), true, Some("KDE")));
        assert!(!titlebar_choice_for(Some("1"), false, None));
        assert!(titlebar_choice_for(Some("yes"), true, None));
    }

    #[test]
    fn breeze_buttons_only_on_kde_with_lyras_frame() {
        assert!(breeze_caption_for(None, Some("KDE"), false));
        assert!(!breeze_caption_for(None, Some("KDE"), true));
        assert!(breeze_caption_for(Some("1"), Some("KDE"), true));
        assert!(!breeze_caption_for(Some("0"), Some("KDE"), false));
        assert!(!breeze_caption_for(None, Some("ubuntu:GNOME"), false));
        assert!(!breeze_caption_for(None, None, false));
    }
}
