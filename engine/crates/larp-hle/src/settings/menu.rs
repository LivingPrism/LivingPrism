//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). While it is open, and
//! until everything is let go after it closes, the title is given no pad
//! or keyboard input. Drawn by `larp_gpu::overlay`.

use std::time::{Duration, Instant};

use larp_game::settings::{Page, Target, When};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

use crate::modules::gameinput::mouse;

use super::{Pick, QUEUED, State, file, save, share, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// Not the menu's: F7 switches the `first_person` option, menu open or not.
pub const FIRST_PERSON: u32 = 0x200;
/// The row picked back to its default (X on a pad, Space).
pub const RESET: u32 = 0x400;
/// Every option of the tab back to its default, asked first (Y on a pad, F).
pub const RESET_ALL: u32 = 0x800;

/// Native `CSettingsScreen` action handed back to `gameinput` when closing the
/// in-tab Graphics overlay via keyboard (`Q`/`E`/`Tab`/`PgUp`/`PgDn`/`Esc`/`Backspace`)
/// so the virtual gamepad emits the exact expected tab/back button (`LEFT_SHOULDER`,
/// `RIGHT_SHOULDER`, or `B`) without leaking conflicting MnK bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InTabHandoff {
    PrevTab,
    NextTab,
    Back,
}

/// Outcome of feeding one input poll into the settings menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollOutcome {
    /// True while the overlay owns input and the title receives rest state.
    pub blocked: bool,
    /// Set when the native in-tab Graphics overlay just closed via `PREV_PAGE`,
    /// `NEXT_PAGE`, or `BACK`; `gameinput` emits a virtual-pad pulse when the
    /// press came from keyboard (and leaves physical gamepad buttons as direct
    /// zero-latency passthrough).
    pub handoff: Option<InTabHandoff>,
}

/// Whether legacy F10 / controller-chord debug overlay mode is enabled
/// (`LARP_F10_DEBUG=1`). Default is OFF: normal gameplay uses the native
/// in-game `Settings -> Graphics` tab and clean AAA PC Graphics overlay.
pub fn f10_debug_enabled() -> bool {
    #[cfg(test)]
    match F10_DEBUG_TEST_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| parse_f10_debug(std::env::var("LARP_F10_DEBUG").ok().as_deref()))
}

fn parse_f10_debug(raw: Option<&str>) -> bool {
    let Some(v) = raw else { return false };
    let t = v.trim();
    t == "1"
        || t.eq_ignore_ascii_case("on")
        || t.eq_ignore_ascii_case("true")
        || t.eq_ignore_ascii_case("yes")
}

#[cfg(test)]
static F10_DEBUG_TEST_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
pub(crate) fn set_f10_debug_override_for_test(on: Option<bool>) {
    let v = match on {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    F10_DEBUG_TEST_OVERRIDE.store(v, std::sync::atomic::Ordering::Relaxed);
}

/// Opens the clean AAA PC Graphics overlay inside GTA VI's native
/// `Settings -> Graphics` (`الرسوميات`) tab. Safe no-op if before settings
/// initialization.
pub fn open_graphics_menu() {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    let was_open = s.menu.open && s.menu.in_tab && !s.menu.restart_modal_only;
    s.menu.open = true;
    s.menu.in_tab = true;
    s.menu.restart_modal_only = false;
    s.menu.opened_from_hook = true;
    s.menu.swallow = None;
    s.menu.note = None;
    s.menu.review = None;
    s.menu.look.choosing = None;
    s.menu.look.ask_reset = false;
    s.menu.look.restart_confirm = None;
    super::set_menu_open(true);
    if !was_open {
        if s.menu.restart_snapshot.is_none() {
            snapshot_restart_settings(s);
        }
        show(s);
        tracing::info!("settings: opened native in-tab Graphics menu");
    }
}

/// Opens the standalone GPU-rendered LivingPrism Settings overlay directly from
/// the pre-game Landing Screen `[Y]` (`Settings` / `الإعدادات`) prompt, where
/// GTA VI's pause/settings Scaleform `.gfx` assets are not yet mounted.
/// Closes cleanly on `[B]` / `Esc` back to the Landing Screen with zero soft-lock.
pub fn open_landing_settings_menu() {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    let was_open = s.menu.open && !s.menu.restart_modal_only;
    s.menu.open = true;
    s.menu.in_tab = false;
    s.menu.restart_modal_only = false;
    s.menu.opened_from_hook = true;
    s.menu.swallow = None;
    s.menu.note = None;
    s.menu.review = None;
    s.menu.look.choosing = None;
    s.menu.look.ask_reset = false;
    s.menu.look.restart_confirm = None;
    super::set_menu_open(true);
    if !was_open {
        snapshot_restart_settings(s);
        show(s);
        tracing::info!("settings: opened standalone Landing Settings overlay");
    }
}

/// Closes the in-tab Graphics overlay cleanly when the game switches to
/// another Settings tab or exits `CSettingsScreen::Shutdown`. Never arms
/// post-close input swallow so the game's tab switch / exit completes cleanly.
pub fn close_graphics_menu() {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    if !s.menu.open || !s.menu.in_tab {
        return;
    }
    close_passthrough(s);
    tracing::debug!("settings: closed native in-tab Graphics menu");
}

/// Captures the pre-session snapshot of all options when entering GTA VI's
/// native in-game `CSettingsScreen` (`OnEnter`), so exiting can accurately
/// detect whether any restart-required (`When::Start(_)`) setting changed.
pub fn begin_native_settings_session() {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    snapshot_restart_settings(s);
}

/// Returns `true` when one or more unlocked restart-required (`When::Start(_)`)
/// settings differ from their pre-session snapshot.
pub fn has_pending_restart_changes() -> bool {
    let guard = state();
    let Some(s) = guard.as_ref() else {
        return false;
    };
    has_pending_restart_changes_in(s)
}

/// Clears any stored pre-session restart snapshot when exiting native Settings
/// without pending restart-required edits.
pub fn clear_restart_session() {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    s.menu.restart_snapshot = None;
}

/// Opens the classic GTA V PC Restart Confirmation Modal directly over the
/// live game frame (without drawing the full settings screen behind it).
pub fn open_restart_confirm_modal() {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    s.menu.open = true;
    s.menu.in_tab = false;
    s.menu.restart_modal_only = true;
    s.menu.opened_from_hook = true;
    s.menu.swallow = None;
    s.menu.note = None;
    s.menu.review = None;
    s.menu.look.choosing = None;
    s.menu.look.ask_reset = false;
    s.menu.look.restart_confirm = Some(super::look::RestartChoice::RestartNow);
    super::set_menu_open(true);
    show(s);
    tracing::info!("settings: opened standalone Restart Confirmation modal");
}

/// Whether the last press came from a pad (the new look shows its buttons).
pub fn from_pad(pad: bool) {
    if let Some(s) = state().as_mut() {
        s.menu.look.pad = pad;
    }
}

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);
/// Upper bound on post-close / post-rebind input swallowing: long enough for
/// a slow controller close chord (e.g. holding View+Menu for ~1 s so View does
/// not leak into the title and open the map), yet short enough that a genuinely
/// stuck key or button cannot permanently lock out input devices (#1254).
pub(crate) const SWALLOW_MAX: Duration = Duration::from_secs(2);

/// Tracks every digital input held when closing the F10 menu (or finishing a
/// key rebind) so held keys/buttons are swallowed until released or
/// [`SWALLOW_MAX`] elapses. Analog stick/trigger drift or unrelated inputs
/// pressed after close cannot hold input blocked (#1254).
#[derive(Clone, Debug)]
pub(crate) struct Swallow {
    actions: u32,
    pad_buttons: u32,
    vks: Vec<u8>,
    deadline: Instant,
}

impl Swallow {
    pub(crate) fn start(actions: u32, pad_buttons: u32, raw_vks: &[u8], now: Instant) -> Self {
        Self {
            actions,
            pad_buttons,
            vks: raw_vks.to_vec(),
            deadline: now + SWALLOW_MAX,
        }
    }

    fn any_held(&self, held: u32, pad_buttons: u32, raw_vks: &[u8]) -> bool {
        // Directions also come from the analog stick. Physical D-pad buttons
        // and arrow keys are already tracked by their own bits and key codes.
        (held & self.actions & !DIRECTIONS) != 0
            || (pad_buttons & self.pad_buttons) != 0
            || self.vks.iter().any(|vk| raw_vks.contains(vk))
    }

    pub(crate) fn active(&self, held: u32, pad_buttons: u32, raw_vks: &[u8], now: Instant) -> bool {
        if now >= self.deadline {
            return false;
        }
        self.any_held(held, pad_buttons, raw_vks)
    }
}

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

const PAGE_COUNT: usize = 3;
const TAB_PICTURE: usize = 0;
const TAB_CONTROLS: usize = 1;
const TAB_UNTESTED: usize = 2;

/// Look sensitivity multiplier presets offered in `F10 -> Controls`.
const SENS_STEPS: &[f32] = &[
    0.20, 0.35, 0.50, 0.75, 1.00, 1.25, 1.50, 2.00, 2.50, 3.00, 4.00, 5.00,
];

/// Rows of the `Controls` tab: MnK options, rebindable actions, and Reset.
#[derive(Clone, Copy, Debug)]
enum ControlRow {
    Profile,
    Enabled,
    Sensitivity,
    InvertY,
    WheelInvert,
    VehicleAutoCenter,
    KeyboardDriving,
    Bind(usize),
    ResetDefaults,
}

fn control_rows() -> Vec<ControlRow> {
    let mut rows = vec![
        ControlRow::Profile,
        ControlRow::Enabled,
        ControlRow::Sensitivity,
        ControlRow::InvertY,
        ControlRow::WheelInvert,
        ControlRow::VehicleAutoCenter,
        ControlRow::KeyboardDriving,
    ];
    for i in 0..mouse::CONTROLS.len() {
        rows.push(ControlRow::Bind(i));
    }
    rows.push(ControlRow::ResetDefaults);
    rows
}

#[derive(Clone, Copy, Debug)]
struct Rebind {
    control_idx: usize,
    /// Wait for the Enter/A press that started rebinding to be released first.
    wait_release: bool,
}

#[derive(Default)]
pub(super) struct Menu {
    pub(super) open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; PAGE_COUNT],
    top: [usize; PAGE_COUNT],
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default on settings pages).
    edit: Option<usize>,
    /// While waiting for the user to press a key to rebind.
    rebind: Option<Rebind>,
    /// Ignore navigation keys until the bound key is released after a rebind finishes.
    rebind_swallow: Option<Swallow>,
    /// After the import's file dialog closed: `(started, until)` — the menu and
    /// title get no input until every key has been up for `DIALOG_RELEASE`,
    /// bounded by `started + SWALLOW_MAX` so a stuck key cannot wedge input.
    dialog_release: Option<(Instant, Instant)>,
    /// What was held at the last poll.
    held: u32,
    /// Digital gamepad button bitmask from the current poll (for targeted close swallow).
    last_pad_buttons: u32,
    /// Raw keyboard virtual keys from the current poll (for targeted close swallow).
    last_vks: Vec<u8>,
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    /// Closed, and the title ignores everything held at close until released (bounded by `SWALLOW_MAX`).
    swallow: Option<Swallow>,
    /// A line for the next panel (a confirmation or refused change).
    pub(super) note: Option<String>,
    /// The menu's own file (style, console, see-through and the start
    /// options), as key and value; `None` until read.
    values: Option<std::collections::BTreeMap<String, String>>,
    /// Where the cursor is in the new look.
    pub(super) look: super::look::Place,
    /// The recommended settings for this PC, asked about (`super::recommend`):
    /// while it is there the menu shows it and it takes every press.
    pub(super) review: Option<super::recommend::Review>,
    /// The first start's question waits for the title's first poll of its input.
    pub(super) prompt_due: bool,
    /// Opened externally from the native in-game `Settings -> Graphics` tab:
    /// the next input poll latches any activating keys/buttons as already held
    /// so RB/E/Enter/click does not leak into the first menu action.
    opened_from_hook: bool,
    /// True while hosted live inside GTA VI's real `Settings -> Graphics` tab
    /// (transparent top bar, single list, seamless L1/R1/B passthrough).
    pub(super) in_tab: bool,
    /// Pre-session snapshot of `wanted` picks for every option in `s.opts`.
    /// Captured when entering Settings (Landing `[Y]`, F10, or native
    /// `CSettingsScreen::OnEnter`) to detect pending `When::Start(_)` changes
    /// and support `Discard Changes` in the Restart Confirmation Modal.
    pub(super) restart_snapshot: Option<Vec<Pick>>,
    /// True when showing ONLY the standalone GTA V PC Restart Confirmation
    /// Modal directly over the live game frame (after exiting native
    /// `CSettingsScreen`).
    pub(super) restart_modal_only: bool,
}

pub(super) fn snapshot_restart_settings(s: &mut State) {
    s.menu.restart_snapshot = Some(s.opts.iter().map(|o| o.wanted).collect());
}

pub(super) fn has_pending_restart_changes_in(s: &State) -> bool {
    let Some(snap) = s.menu.restart_snapshot.as_ref() else {
        return false;
    };
    s.opts.iter().enumerate().any(|(i, o)| {
        o.env.is_none()
            && matches!(o.when(s.live), When::Start(_))
            && snap.get(i).is_some_and(|&before| before != o.wanted)
    })
}

/// Flushes `settings.ini` cleanly before triggering an automatic restart.
pub(super) fn flush_settings_file(s: &State) {
    if s.path.as_os_str().is_empty() {
        return;
    }
    if let Err(e) = save(&s.path, &s.file.text()) {
        tracing::warn!(
            path = %s.path.display(),
            %e,
            "settings: failed to flush settings.ini before restart"
        );
    }
}

/// Reverts every restart-required (`When::Start(_)`) setting modified during
/// the current settings session back to its pre-session snapshot (both
/// in-memory `opt.wanted` and persisted `settings.ini`), leaving live
/// (`When::Now`) settings untouched.
pub(super) fn discard_pending_restart_changes(s: &mut State) {
    let Some(snap) = s.menu.restart_snapshot.take() else {
        return;
    };
    let mut reverted = Vec::new();
    for (i, opt) in s.opts.iter_mut().enumerate() {
        let Some(&before) = snap.get(i) else {
            continue;
        };
        if opt.env.is_some()
            || !matches!(opt.when(s.live), When::Start(_))
            || opt.wanted == before
        {
            continue;
        }
        opt.wanted = before;
        let text = before.map_or("default", |idx| opt.def.choices[idx].text);
        s.file.set(opt.def.key, text, opt.def.page);
        reverted.push(format!("{}={}", opt.def.key, opt.text(before)));
    }
    if !reverted.is_empty() {
        if !s.path.as_os_str().is_empty() {
            if let Err(e) = save(&s.path, &s.file.text()) {
                tracing::warn!(
                    path = %s.path.display(),
                    %e,
                    "settings: failed to save settings.ini after discarding restart-required changes"
                );
            } else {
                println!(
                    "settings       menu: discarded restart-required changes ({}); written to {}",
                    reverted.join(", "),
                    s.path.display()
                );
            }
        } else {
            println!(
                "settings       menu: discarded restart-required changes ({})",
                reverted.join(", ")
            );
        }
    }
}

/// The menu's own file as it stands: read once, then as changed.
fn values(s: &State) -> std::collections::BTreeMap<String, String> {
    s.menu.values.clone().unwrap_or_else(|| super::menu_values(&s.path))
}

/// A value of the menu's own file.
pub(super) fn value(s: &State, key: &str) -> Option<String> {
    match &s.menu.values {
        Some(v) => v.get(key).cloned(),
        None => super::menu_values(&s.path).remove(key),
    }
}

/// A value of the menu's own file set (`None`: taken out) and the file written.
pub(super) fn set_value(s: &mut State, key: &str, to: Option<&str>) {
    let mut v = values(s);
    match to {
        Some(to) => v.insert(key.to_owned(), to.to_owned()),
        None => v.remove(key),
    };
    let text: String = v.iter().map(|(k, x)| format!("{k} = {x}\n")).collect();
    s.menu.values = Some(v);
    if let Err(e) = save(&super::menu_path(&s.path), &text) {
        println!("settings       menu: menu file not written ({e})");
    }
}

/// Whether the classic panel is shown: only under `LARP_F10_DEBUG=1` when
/// NOT hosted inside GTA VI's native Settings tab and the menu file does not
/// ask for the new look.
pub(super) fn classic(s: &State) -> bool {
    !s.menu.in_tab && f10_debug_enabled() && value(s, "style").as_deref() != Some("new")
}

/// The console chosen for the next start (true: Series S).
pub(super) fn series_s(s: &State) -> bool {
    match value(s, "console").as_deref() {
        Some("series-s") => true,
        Some("series-x") => false,
        _ => crate::console::current() == crate::console::Console::SeriesS,
    }
}

/// Whether the command line fixed the console.
pub(super) fn console_fixed() -> bool {
    super::CONSOLE_FROM_COMMAND_LINE.load(std::sync::atomic::Ordering::Relaxed)
}

/// The see-through choices of the new look's background, in percent.
pub(super) const SEES: [u8; 9] = [0, 10, 20, 30, 40, 50, 60, 70, 80];
/// Darner's: a fifth of the game shows through.
pub(super) const SEE_DEFAULT: u8 = 20;

/// How much of the game shows through the new look, in percent.
pub(super) fn see(s: &State) -> u8 {
    value(s, "see").and_then(|v| v.parse().ok()).filter(|v| SEES.contains(v)).unwrap_or(SEE_DEFAULT)
}

/// The see-through set to `to` and kept in the menu's file.
pub(super) fn set_see(s: &mut State, to: u8) {
    set_value(s, "see", Some(&to.to_string()));
}

/// The other console for the next start.
pub(super) fn switch_console(s: &mut State) {
    let to = !series_s(s);
    set_value(s, "console", Some(if to { "series-s" } else { "series-x" }));
    println!("settings       menu: console at the next start -> {}", if to { "Series S" } else { "Series X" });
}

/// The other style, kept in its file.
pub(super) fn switch_style(s: &mut State) {
    let to = !classic(s);
    set_value(s, "style", Some(if to { "classic" } else { "new" }));
}

/// The options of a settings page (`TAB_PICTURE` or `TAB_UNTESTED`), by index.
fn on_page(s: &State, page: usize) -> Vec<usize> {
    let target = match page {
        TAB_PICTURE => Page::Picture,
        TAB_UNTESTED => Page::Untested,
        _ => return Vec::new(),
    };
    let mut list: Vec<usize> = (0..s.opts.len())
        .filter(|&i| s.opts[i].def.page == target)
        .collect();
    // The first page ends with the menu's style (the way to the new look) and
    // the export and import of the settings.
    if page == TAB_PICTURE {
        list.extend([STYLE_ROW, EXPORT_ROW, IMPORT_ROW, RECOMMEND_ROW]);
    }
    list
}

/// The menu's style as a row of the classic panel (not one of the options).
const STYLE_ROW: usize = usize::MAX;
/// The settings export and import, rows of the classic panel after the style.
const EXPORT_ROW: usize = usize::MAX - 1;
const IMPORT_ROW: usize = usize::MAX - 2;
/// The recommended settings for this PC, reviewed before anything changes.
const RECOMMEND_ROW: usize = usize::MAX - 3;

/// Whether a row of a page is one of these and no option.
fn special(o: usize) -> bool {
    o >= RECOMMEND_ROW
}

/// Where `pick` stands in an option's picks: the default first.
pub(super) fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

pub(super) fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// Whether the menu is shown (the map's mouse stays out of the way while it is).
pub fn is_open() -> bool {
    super::menu_open()
}

fn nearest_sens_idx(sens: f32) -> usize {
    SENS_STEPS
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            ((*a - sens).abs())
                .partial_cmp(&((*b - sens).abs()))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map_or(4, |(i, _)| i)
}

/// How long every key must be up after the import's file dialog closed.
const DIALOG_RELEASE: Duration = Duration::from_millis(300);

/// One poll while the menu waits for the keys to come up after the file
/// dialog: the deadline to keep waiting for, or `None` when it is over. A key
/// down (the dialog's Enter, Esc, a click) puts the deadline off again.
fn release_step(until: Instant, now: Instant, anything: bool) -> Option<Instant> {
    if anything {
        Some(now + DIALOG_RELEASE)
    } else if now >= until {
        None
    } else {
        Some(until)
    }
}

/// Bounded variant of [`release_step`]: caps the post-dialog wait at
/// `started + SWALLOW_MAX` so a stuck key cannot wedge input indefinitely.
fn release_step_bounded(started: Instant, until: Instant, now: Instant, anything: bool) -> Option<Instant> {
    let cap = started + SWALLOW_MAX;
    if now >= cap {
        return None;
    }
    release_step(until.min(cap), now, anything).map(|next| next.min(cap))
}

/// Advances the post-close swallow state when the menu is closed.
/// Returns `(block_title, expired_while_held)` and clears `swallow` once
/// released or past [`SWALLOW_MAX`].
fn post_close_step(
    swallow: &mut Option<Swallow>,
    held: u32,
    pad_buttons: u32,
    raw_vks: &[u8],
    now: Instant,
) -> (bool, bool) {
    let Some(sw) = swallow.as_ref() else {
        return (false, false);
    };
    if sw.active(held, pad_buttons, raw_vks, now) {
        return (true, false);
    }
    let expired_while_held = sw.any_held(held, pad_buttons, raw_vks);
    *swallow = None;
    (false, expired_while_held)
}

/// The menu's share of a poll of the input: `held` menu actions, `pad_buttons`
/// (OR of digital button bitmasks across connected pads, excluding analog
/// stick/trigger drift), and `raw_vks` (currently held keyboard virtual keys).
/// Returns true if the title is to get no input from this poll.
pub fn input_with_state(held: u32, pad_buttons: u32, raw_vks: &[u8]) -> bool {
    input_with_outcome(held, pad_buttons, raw_vks).blocked
}

/// Same as [`input_with_state`], also reporting any [`InTabHandoff`] action
/// when closing the native in-tab Graphics overlay so `gameinput` can pulse
/// the exact native virtual-pad button for keyboard users.
pub fn input_with_outcome(held: u32, pad_buttons: u32, raw_vks: &[u8]) -> PollOutcome {
    const BLOCKED: PollOutcome = PollOutcome { blocked: true, handoff: None };
    const PASS: PollOutcome = PollOutcome { blocked: false, handoff: None };
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return PASS;
    };
    let now = Instant::now();
    s.menu.last_pad_buttons = pad_buttons;
    s.menu.last_vks.clear();
    s.menu.last_vks.extend_from_slice(raw_vks);
    // The settings import's file dialog ran on a thread of its own: take its
    // result, and give the title and the menu nothing while it is open.
    if let Some(result) = share::take_picked() {
        let note = share::finish_pick(s, result);
        s.menu.note = Some(note);
        s.menu.held = held;
        s.menu.dialog_release = Some((now, now + DIALOG_RELEASE));
        if s.menu.open {
            show(s);
        }
        return BLOCKED;
    }
    if share::picking() {
        s.menu.held = held;
        return BLOCKED;
    }
    if let Some((started, until)) = s.menu.dialog_release {
        let dialog_held = held != 0 || pad_buttons != 0 || !raw_vks.is_empty();
        s.menu.dialog_release = release_step_bounded(started, until, now, dialog_held).map(|next| (started, next));
        // The wait can end by the cap with a key still down: remember it as
        // held, so the next poll does not take it for a fresh press.
        s.menu.held = held;
        return BLOCKED;
    }
    // While listening for a keybind press, capture the next keyboard key.
    if s.menu.open
        && let Some(mut rb) = s.menu.rebind
    {
        if rb.wait_release {
            let _ = mouse::take_rebind_mouse_vk();
            if (held & CONFIRM) == 0 && raw_vks.is_empty() {
                rb.wait_release = false;
                s.menu.rebind = Some(rb);
            }
            s.menu.held = held;
            return BLOCKED;
        }
        // Prefer a side/middle mouse button click or non-modifier keyboard key
        // if multiple keys are held at once, while still allowing standalone
        // Shift / Ctrl / Alt bindings.
        let is_modifier = |vk: u8| matches!(vk, 0x10..=0x12 | 0xA0..=0xA5);
        let key_vk = mouse::take_rebind_mouse_vk()
            .or_else(|| {
                raw_vks
                    .iter()
                    .copied()
                    .find(|&vk| vk != 0x79 && !is_modifier(vk))
            })
            .or_else(|| raw_vks.iter().copied().find(|&vk| vk != 0x79));
        if let Some(vk) = key_vk {
            s.menu.rebind = None;
            mouse::set_capturing_rebind(false);
            s.menu.rebind_swallow = Some(Swallow::start(held, pad_buttons, raw_vks, now));
            s.menu.held = held;
            let meta = mouse::CONTROLS[rb.control_idx];
            if vk == 0x1B {
                s.menu.note = Some("Rebind cancelled.".to_owned());
            } else if vk == 0x2E {
                match mouse::clear_control(meta.key) {
                    Ok(path) => {
                        s.menu.note = Some(format!(
                            "Cleared {} (saved to {}).",
                            meta.label,
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                    Err(e) => {
                        s.menu.note = Some(format!("Cleared {} (save failed: {e}).", meta.label));
                    }
                }
            } else {
                match mouse::rebind_control(meta.key, vk) {
                    Ok((name, path)) => {
                        println!(
                            "controls       rebound {} -> {} (written to {})",
                            meta.key,
                            name,
                            path.display()
                        );
                        s.menu.note = Some(format!(
                            "Bound {} -> {name} (saved to {}).",
                            meta.label,
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                    Err(e) => {
                        s.menu.note = Some(format!(
                            "Bound {} live, but could not save controls.ini ({e}).",
                            meta.label
                        ));
                    }
                }
            }
            show(s);
        }
        return BLOCKED;
    }

    if s.menu.open
        && let Some(ref sw) = s.menu.rebind_swallow
    {
        if !sw.active(held, pad_buttons, raw_vks, now) {
            s.menu.rebind_swallow = None;
            s.menu.held = held;
        } else {
            s.menu.held = held;
            return BLOCKED;
        }
    }

    // The first start's question (`super::recommend::offer`): shown once the
    // title polls its input, what is held now not taken as a press.
    if s.menu.prompt_due && !s.menu.open {
        s.menu.prompt_due = false;
        if super::recommend::open(s, true) {
            s.menu.open = true;
            super::set_menu_open(true);
            s.menu.swallow = None;
            s.menu.held = held;
            show(s);
            return BLOCKED;
        }
    }

    if s.menu.open && s.menu.opened_from_hook {
        s.menu.opened_from_hook = false;
        const ENTRY_MASK: u32 = PREV_PAGE | NEXT_PAGE | CONFIRM | BACK | TOGGLE | RESET | RESET_ALL;
        let activating = held & ENTRY_MASK;
        if activating != 0 {
            s.menu.held = activating;
            return BLOCKED;
        }
        s.menu.held = 0;
    }

    let pressed = held & !s.menu.held;
    s.menu.held = held;
    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        // Its choices are off, on.
        change(s, o, Some(usize::from(!crate::firstperson::on())));
        if s.menu.open {
            show(s);
        }
    }
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            if s.menu.restart_modal_only {
                s.menu.restart_snapshot = None;
            }
            close(s);
            return BLOCKED;
        } else if f10_debug_enabled() {
            s.menu.open = true;
            s.menu.in_tab = false;
            s.menu.restart_modal_only = false;
            s.menu.look.restart_confirm = None;
            snapshot_restart_settings(s);
            super::set_menu_open(true);
            s.menu.swallow = None;
            show(s);
            return BLOCKED;
        }
    }
    if !s.menu.open {
        let snapshot = s.menu.swallow.as_ref().map(|sw| (sw.actions, sw.pad_buttons));
        let (block, expired_while_held) = post_close_step(&mut s.menu.swallow, held, pad_buttons, raw_vks, now);
        if expired_while_held && let Some((actions, sw_pad)) = snapshot {
            tracing::warn!(
                actions = held & actions,
                pad_buttons = pad_buttons & sw_pad,
                "settings menu: post-close input swallow expired after {} ms with closing input still held",
                SWALLOW_MAX.as_millis()
            );
        }
        return PollOutcome { blocked: block, handoff: None };
    }
    // Seamless native in-tab handoff: when hosted inside GTA VI's real
    // Settings -> Graphics (`الرسوميات`) tab with no sub-modal open, pressing
    // L1/R1 (Q/E/Tab/PgUp/PgDn) or B/Esc/Backspace closes our overlay WITHOUT
    // swallowing the press and reports the exact `InTabHandoff` action so
    // `gameinput` can synthesize `LEFT_SHOULDER`/`RIGHT_SHOULDER`/`B` for
    // keyboard users (and pass physical gamepad buttons straight through).
    if s.menu.in_tab
        && s.menu.review.is_none()
        && s.menu.look.choosing.is_none()
        && !s.menu.look.ask_reset
        && s.menu.look.restart_confirm.is_none()
        && (pressed & (PREV_PAGE | NEXT_PAGE | BACK)) != 0
    {
        let handoff = if (pressed & PREV_PAGE) != 0 {
            InTabHandoff::PrevTab
        } else if (pressed & NEXT_PAGE) != 0 {
            InTabHandoff::NextTab
        } else {
            InTabHandoff::Back
        };
        close_passthrough(s);
        return PollOutcome { blocked: false, handoff: Some(handoff) };
    }
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    BLOCKED
}

pub(super) fn close(s: &mut State) {
    s.menu.open = false;
    s.menu.in_tab = false;
    s.menu.restart_modal_only = false;
    s.menu.opened_from_hook = false;
    s.menu.review = None;
    s.menu.look.choosing = None;
    s.menu.look.ask_reset = false;
    s.menu.look.restart_confirm = None;
    super::set_menu_open(false);
    s.menu.edit = None;
    s.menu.rebind = None;
    s.menu.rebind_swallow = None;
    s.menu.dialog_release = None;
    mouse::set_capturing_rebind(false);
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = Some(Swallow::start(
        s.menu.held,
        s.menu.last_pad_buttons,
        &s.menu.last_vks,
        Instant::now(),
    ));
    overlay::hide();
}

/// Closes the menu without arming post-close input swallow (used when handing
/// L1/R1/B/Esc seamlessly back to GTA VI's native Settings screen, or on
/// `CSettingsScreen::Shutdown`).
pub(super) fn close_passthrough(s: &mut State) {
    s.menu.open = false;
    s.menu.in_tab = false;
    s.menu.restart_modal_only = false;
    s.menu.opened_from_hook = false;
    s.menu.review = None;
    s.menu.look.choosing = None;
    s.menu.look.ask_reset = false;
    s.menu.look.restart_confirm = None;
    super::set_menu_open(false);
    s.menu.edit = None;
    s.menu.rebind = None;
    s.menu.rebind_swallow = None;
    s.menu.dialog_release = None;
    mouse::set_capturing_rebind(false);
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = None;
    overlay::hide();
}

fn keep_cursor_in_view(s: &mut State) {
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

fn act_on(s: &mut State, act: u32) {
    if s.menu.review.is_some() {
        super::recommend::act_on(s, act);
        return;
    }
    if s.menu.restart_modal_only || !classic(s) {
        super::look::act_on(s, act);
        return;
    }
    let page = s.menu.page;
    if page == TAB_CONTROLS {
        act_on_controls(s, act);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    s.menu.note = None;
    if o == STYLE_ROW && act & CONFIRM != 0 {
        switch_style(s);
        return;
    }
    if o == EXPORT_ROW && act & CONFIRM != 0 {
        s.menu.note = Some(share::export(s));
        return;
    }
    if o == IMPORT_ROW && act & CONFIRM != 0 {
        s.menu.note = Some(share::start_import(s));
        return;
    }
    if o == RECOMMEND_ROW && act & CONFIRM != 0 {
        super::recommend::open(s, false);
        return;
    }
    if let Some(e) = s.menu.edit.filter(|_| !special(o)) {
        let n = s.opts[o].def.choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            change(s, o, pick(e));
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 && !special(o) {
        match s.opts[o].env_var() {
            Some(var) => {
                s.menu.note = Some(larp_core::i18n::format("menu.note.fixed_by_env", &[&var]));
            }
            None => s.menu.edit = Some(index(s.opts[o].wanted)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    keep_cursor_in_view(s);
}

fn control_choice_count(row: ControlRow) -> usize {
    match row {
        ControlRow::Enabled
        | ControlRow::InvertY
        | ControlRow::WheelInvert
        | ControlRow::KeyboardDriving
        | ControlRow::ResetDefaults => 2,
        ControlRow::VehicleAutoCenter | ControlRow::Profile => 3,
        ControlRow::Sensitivity => SENS_STEPS.len(),
        ControlRow::Bind(_) => 0,
    }
}

fn control_current_edit_idx(row: ControlRow) -> usize {
    match row {
        ControlRow::Profile => mouse::Profile::ALL
            .iter()
            .position(|&p| p == mouse::profile())
            .unwrap_or(0),
        ControlRow::Enabled => usize::from(mouse::live_enabled()),
        ControlRow::Sensitivity => nearest_sens_idx(mouse::look_sensitivity()),
        ControlRow::InvertY => usize::from(mouse::look_invert_y()),
        ControlRow::WheelInvert => usize::from(mouse::wheel_invert()),
        ControlRow::VehicleAutoCenter => match mouse::vehicle_auto_center_mode() {
            mouse::AutoCenterMode::Off => 0,
            mouse::AutoCenterMode::Auto => 1,
            mouse::AutoCenterMode::On => 2,
        },
        ControlRow::KeyboardDriving => usize::from(mouse::keyboard_driving_wanted()),
        ControlRow::ResetDefaults => 0,
        ControlRow::Bind(_) => 0,
    }
}

fn control_edit_choice_text(row: ControlRow, idx: usize) -> String {
    match row {
        ControlRow::Profile => mouse::Profile::ALL[idx.min(mouse::Profile::ALL.len() - 1)]
            .label()
            .to_owned(),
        ControlRow::Enabled
        | ControlRow::InvertY
        | ControlRow::WheelInvert => {
            if idx == 0 {
                "off".to_owned()
            } else {
                "on".to_owned()
            }
        }
        ControlRow::KeyboardDriving => larp_core::i18n::text(if idx == 0 {
            "menu.choice.off"
        } else {
            "menu.choice.on"
        })
        .to_owned(),
        ControlRow::VehicleAutoCenter => match idx {
            0 => "off".to_owned(),
            1 => "auto (1.5s)".to_owned(),
            _ => "on".to_owned(),
        },
        ControlRow::Sensitivity => format!("{:.2}", SENS_STEPS[idx.min(SENS_STEPS.len() - 1)]),
        ControlRow::ResetDefaults => match idx {
            1 => "Classic PC".to_owned(),
            _ => "cancel".to_owned(),
        },
        ControlRow::Bind(_) => String::new(),
    }
}

fn apply_control_edit(s: &mut State, row: ControlRow, idx: usize) {
    let res = match row {
        ControlRow::Profile => {
            let p = mouse::Profile::ALL[idx.min(mouse::Profile::ALL.len() - 1)];
            if p == mouse::profile() {
                return;
            }
            mouse::set_profile(p).map(|path| {
                format!(
                    "Controls profile -> {} ({}){}",
                    p.label(),
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    if p == mouse::Profile::Custom {
                        ": bindings kept."
                    } else {
                        ": all bindings replaced."
                    }
                )
            })
        }
        ControlRow::Enabled => {
            let on = idx != 0;
            mouse::set_live_enabled(on).map(|p| {
                format!(
                    "Mouse & keyboard -> {} ({})",
                    if on { "on" } else { "off" },
                    p.file_name().unwrap_or_default().to_string_lossy()
                )
            })
        }
        ControlRow::Sensitivity => {
            let sens = SENS_STEPS[idx.min(SENS_STEPS.len() - 1)];
            mouse::set_sensitivity(sens).map(|p| {
                format!(
                    "Mouse sensitivity -> {sens:.2} ({})",
                    p.file_name().unwrap_or_default().to_string_lossy()
                )
            })
        }
        ControlRow::InvertY => {
            let on = idx != 0;
            mouse::set_invert_y(on).map(|p| {
                format!(
                    "Invert mouse Y -> {} ({})",
                    if on { "on" } else { "off" },
                    p.file_name().unwrap_or_default().to_string_lossy()
                )
            })
        }
        ControlRow::WheelInvert => {
            let on = idx != 0;
            mouse::set_wheel_invert(on).map(|p| {
                format!(
                    "Invert wheel scroll -> {} ({})",
                    if on { "on" } else { "off" },
                    p.file_name().unwrap_or_default().to_string_lossy()
                )
            })
        }
        ControlRow::VehicleAutoCenter => {
            let mode = match idx {
                0 => mouse::AutoCenterMode::Off,
                1 => mouse::AutoCenterMode::Auto,
                _ => mouse::AutoCenterMode::On,
            };
            mouse::set_vehicle_auto_center_mode(mode).map(|p| {
                format!(
                    "Vehicle auto-center -> {} ({})",
                    mode.as_str(),
                    p.file_name().unwrap_or_default().to_string_lossy()
                )
            })
        }
        ControlRow::KeyboardDriving => {
            let on = idx != 0;
            mouse::set_keyboard_driving(on).map(|p| {
                let value = larp_core::i18n::text(if on { "menu.choice.on" } else { "menu.choice.off" });
                let file = p.file_name().unwrap_or_default().to_string_lossy();
                larp_core::i18n::format(
                    "controls.saved.keyboard_driving",
                    &[&value, &file],
                )
            })
        }
        ControlRow::ResetDefaults => match idx {
            1 => mouse::reset_defaults().map(|p| {
                format!(
                    "Reset all controls to Classic PC defaults ({}).",
                    p.file_name().unwrap_or_default().to_string_lossy()
                )
            }),
            _ => return,
        },
        ControlRow::Bind(_) => return,
    };
    match res {
        Ok(msg) => {
            println!("controls       menu: {msg}");
            s.menu.note = Some(msg);
        }
        Err(e) => {
            s.menu.note = Some(format!(
                "Applied live, but failed to save controls.ini ({e})."
            ));
        }
    }
}

/// Changes keyboard driving from either menu style. It applies at once.
pub(super) fn set_keyboard_driving(s: &mut State, on: bool) {
    apply_control_edit(s, ControlRow::KeyboardDriving, usize::from(on));
}

fn act_on_controls(s: &mut State, act: u32) {
    let rows = control_rows();
    let at = s.menu.cursor[TAB_CONTROLS].min(rows.len().saturating_sub(1));
    let Some(&cur) = rows.get(at) else { return };
    s.menu.note = None;

    if let Some(e) = s.menu.edit {
        let n = control_choice_count(cur);
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            apply_control_edit(s, cur, e);
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }

    if act & UP != 0 {
        s.menu.cursor[TAB_CONTROLS] = (at + rows.len() - 1) % rows.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[TAB_CONTROLS] = (at + 1) % rows.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (TAB_CONTROLS + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (TAB_CONTROLS + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        match cur {
            ControlRow::Enabled if mouse::controls_mode() == mouse::ControlsMode::Pad => {
                s.menu.note = Some(
                    "Fixed by LARP_CONTROLS=pad in the environment: not changed here.".to_owned(),
                );
            }
            ControlRow::Bind(control_idx) => {
                mouse::set_capturing_rebind(true);
                s.menu.rebind = Some(Rebind {
                    control_idx,
                    wait_release: true,
                });
                s.menu.note = Some(
                    "Press any keyboard key or Mouse3/4/5 (Esc cancels, Del clears).".to_owned(),
                );
            }
            _ => {
                s.menu.edit = Some(control_current_edit_idx(cur));
            }
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    keep_cursor_in_view(s);
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
pub(super) fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = if s.path.as_os_str().is_empty() {
        "not written (no path)".to_owned()
    } else {
        match save(&s.path, &s.file.text()) {
            Ok(()) => format!("written to {}", s.path.display()),
            Err(e) => format!("not written to {} ({e})", s.path.display()),
        }
    };
    let opt = &mut s.opts[o];
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now {
                "at once, by the layer"
            } else {
                "at the title's frame reset, which the layer asks for"
            }
            .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now {
                "at once"
            } else {
                "at once, by the title's frame reset"
            }
            .to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

/// Words / characters of `text` in lines of at most `width` display columns.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut col = 0usize;
    let mut is_first_word = true;
    for word in text.split_whitespace() {
        let word_w = larp_core::i18n::display_width(word);
        let need_space = usize::from(!is_first_word && col > 0);
        if col > 0 && col + need_space + word_w <= width {
            let line = lines.last_mut().expect("one line at least");
            if need_space > 0 {
                line.push(' ');
                col += 1;
            }
            line.push_str(word);
            col += word_w;
        } else if word_w <= width {
            if col > 0 {
                lines.push(String::new());
            }
            let line = lines.last_mut().expect("one line at least");
            line.push_str(word);
            col = word_w;
        } else {
            // Long CJK run or unspaced token: break on char boundaries by display width.
            if col > 0 && need_space > 0 {
                let first_cw = word.chars().next().map_or(1, larp_core::i18n::char_width);
                if col + 1 + first_cw <= width {
                    lines.last_mut().expect("one line at least").push(' ');
                    col += 1;
                } else {
                    lines.push(String::new());
                    col = 0;
                }
            }
            for ch in word.chars() {
                let cw = larp_core::i18n::char_width(ch);
                if col > 0 && col + cw > width {
                    lines.push(String::new());
                    col = 0;
                }
                lines.last_mut().expect("one line at least").push(ch);
                col += cw;
            }
        }
        is_first_word = false;
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span {
        column,
        text: text.into(),
        tone,
    }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => (larp_core::i18n::text("menu.when.now"), Tone::Now),
        When::Reset => (larp_core::i18n::text("menu.when.reset"), Tone::Now),
        When::Start(_) => (larp_core::i18n::text("menu.when.start"), Tone::Later),
    }
}

pub(super) fn setting_label(def: &larp_game::settings::Setting) -> &str {
    let key = format!("setting.{}.label", def.key);
    larp_core::i18n::lookup(&key).unwrap_or(def.label)
}

pub(super) fn setting_about(def: &larp_game::settings::Setting) -> &str {
    let key = format!("setting.{}.about", def.key);
    larp_core::i18n::lookup(&key).unwrap_or(def.about)
}

/// The tabs' names, as message keys. The Controls tab shares its name with
/// the new look's (`look.tab.controls`), which every locale translates.
const PAGE_NAMES: [&str; 3] = [
    "menu.page.picture",
    "look.tab.controls",
    "menu.page.untested",
];

fn title_row(page: usize) -> Row {
    let mut title = vec![span(1, larp_core::i18n::text("menu.title"), Tone::Heading)];
    let page_names = PAGE_NAMES.map(larp_core::i18n::text);
    let tabs_width: u16 = page_names
        .iter()
        .map(|name| larp_core::i18n::display_width(name) as u16 + 4)
        .sum();
    let mut column = (COLUMNS - 2).saturating_sub(tabs_width);
    for (i, name) in page_names.iter().enumerate() {
        let tone = if i == page { Tone::Value } else { Tone::Dim };
        let text = if i == page {
            format!("[{name}]")
        } else {
            format!(" {name} ")
        };
        let width = larp_core::i18n::display_width(&text) as u16 + 2;
        title.push(span(column, text, tone));
        column += width;
    }
    row(Band::Title, title)
}

fn control_row_info(item: ControlRow) -> (&'static str, String, &'static str, &'static str) {
    let on_off = |v: bool| if v { "on".to_owned() } else { "off".to_owned() };
    match item {
        ControlRow::Profile => (
            "Controls profile",
            mouse::profile().label().to_owned(),
            "preset",
            "Classic PC is the default. Shift runs, Ctrl crouches, and middle click switches panels while Tab is held. Picking a preset replaces every binding.",
        ),
        ControlRow::Enabled => (
            "Mouse & keyboard",
            on_off(mouse::live_enabled()),
            if mouse::controls_mode() == mouse::ControlsMode::Pad {
                "env"
            } else {
                "now"
            },
            "Enable PC mouse & keyboard input (controllers still work; LARP_CONTROLS=pad locks off).",
        ),
        ControlRow::Sensitivity => (
            "Mouse sensitivity",
            format!("{:.2}", mouse::look_sensitivity()),
            "now",
            "Mouse look speed multiplier (works for both stick and direct camera; [ and ] adjust live).",
        ),
        ControlRow::InvertY => (
            "Invert mouse Y",
            on_off(mouse::look_invert_y()),
            "now",
            "Invert vertical mouse camera look.",
        ),
        ControlRow::WheelInvert => (
            "Invert wheel scroll",
            on_off(mouse::wheel_invert()),
            "now",
            "Reverse scroll wheel direction for weapon/radio cycling.",
        ),
        ControlRow::VehicleAutoCenter => (
            "Vehicle auto-center",
            match mouse::vehicle_auto_center_mode() {
                mouse::AutoCenterMode::Off => "off".to_owned(),
                mouse::AutoCenterMode::Auto => "auto (1.5s)".to_owned(),
                mouse::AutoCenterMode::On => "on".to_owned(),
            },
            if crate::vehicle::auto_center_hook_active() {
                "now"
            } else {
                "restart"
            },
            "Vehicle camera auto-center: on (stock), auto (1.5s mouse hold), or off (F8 cycles live when hooked).",
        ),
        ControlRow::KeyboardDriving => (
            larp_core::i18n::text("controls.keyboard_driving.label"),
            larp_core::i18n::text(if mouse::keyboard_driving_wanted() { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
            // (Never "restart": it applies at once, or this build of the title does not have it.)
            "now",
            larp_core::i18n::text("controls.about.keyboard_driving"),
        ),
        ControlRow::Bind(i) => {
            let m = mouse::CONTROLS[i];
            (m.label, mouse::format_binding(m.key), "rebind", m.about)
        }
        ControlRow::ResetDefaults => (
            "Reset / Preset",
            "choose...".to_owned(),
            "action",
            "Reset to the Classic PC layout and default mouse settings.",
        ),
    }
}

fn show_controls(s: &State) {
    let list = control_rows();
    let at = s.menu.cursor[TAB_CONTROLS].min(list.len().saturating_sub(1));
    let top = s.menu.top[TAB_CONTROLS];
    let mut rows = Vec::new();
    rows.push(title_row(TAB_CONTROLS));
    rows.push(row(
        Band::Plain,
        vec![
            span(
                1,
                "Live Mouse & Keyboard settings (saved to controls.ini).",
                Tone::Dim,
            ),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());

    for slot in 0..VISIBLE {
        let Some(&item) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        let (label, value, tag, _) = control_row_info(item);
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, label, label_tone)];
        let tag_tone = match tag {
            "env" => Tone::Fixed,
            "restart" => Tone::Later,
            _ => Tone::Now,
        };
        if selected && s.menu.rebind.is_some() {
            spans.push(span(VALUE_AT, "[ Press key... ]", Tone::Later));
            spans.push(span(WHEN_AT, "listening", Tone::Later));
        } else if selected && let Some(e) = s.menu.edit {
            spans.push(span(
                VALUE_AT,
                format!("< {} >", control_edit_choice_text(item, e)),
                Tone::Value,
            ));
            spans.push(span(WHEN_AT, tag, tag_tone));
        } else {
            spans.push(span(VALUE_AT, value, Tone::Value));
            spans.push(span(WHEN_AT, tag, tag_tone));
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }

    rows.push(rule());
    let selected_about = list
        .get(at)
        .map(|&item| control_row_info(item).3)
        .unwrap_or("");
    let mut about = wrap(selected_about, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }

    let effect_text = if s.menu.rebind.is_some() {
        "Press any keyboard key or Mouse3/4/5 to bind. Esc cancels; Delete clears the binding.".to_owned()
    } else if let Some(ControlRow::Bind(i)) = list.get(at).copied() {
        format!(
            "Default: {}. Applies immediately and updates controls.ini (keycap prompts update on restart).",
            mouse::CONTROLS[i].default_text
        )
    } else {
        "Applies immediately and updates controls.ini. Hotkeys while captured: [ / ] adjust sensitivity."
            .to_owned()
    };
    let mut effect = wrap(&effect_text, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(
            Band::Plain,
            vec![span(
                1,
                line,
                if s.menu.rebind.is_some() {
                    Tone::Later
                } else {
                    Tone::Now
                },
            )],
        ));
    }

    let max_status = (COLUMNS - 2) as usize;
    let mut status = s
        .menu
        .note
        .clone()
        .unwrap_or_else(|| format!("File: {}", mouse::controls_path().display()));
    if status.len() > max_status {
        let keep = max_status.saturating_sub(3);
        let tail: String = status
            .chars()
            .rev()
            .take(keep)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        status = format!("...{tail}");
    }
    rows.push(row(Band::Plain, vec![span(1, status, Tone::Later)]));
    rows.push(rule());
    let hints = if s.menu.rebind.is_some() {
        "Press new key/Mouse3-5   Esc cancel   Delete clear"
    } else if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move  Left/Right tab  Enter edit/rebind  Esc close"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel {
        columns: COLUMNS,
        rows,
    });
}

/// The menu as it stands, shown from the next present: the new look, or
/// the classic panel if it is chosen or the new look cannot be painted.
fn show(s: &mut State) {
    if s.menu.review.is_some() {
        super::recommend::show(s);
        return;
    }
    if (s.menu.restart_modal_only || !classic(s)) && super::look::show(s) {
        return;
    }
    show_classic(s);
}

/// The classic panel for the menu as it stands.
fn show_classic(s: &State) {
    let page = s.menu.page;
    if page == TAB_CONTROLS {
        show_controls(s);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let mut rows = Vec::new();
    rows.push(title_row(page));
    let about_page = match page {
        TAB_PICTURE => larp_core::i18n::text("menu.page_about.picture"),
        _ => larp_core::i18n::text("menu.page_about.untested"),
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, about_page, Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        if special(o) {
            let tone = if selected { Tone::Heading } else { Tone::Text };
            let (label, value, when) = match o {
                STYLE_ROW => ("look.menu_style.label", "look.menu_style.classic", "menu.when.now"),
                EXPORT_ROW => ("look.share.export.label", "look.share.export.value", "menu.when.now"),
                RECOMMEND_ROW => ("recommend.row.label", "recommend.row.value", "menu.when.now"),
                _ => ("look.share.import.label", "look.share.import.value", "menu.when.now"),
            };
            rows.push(row(
                if selected { Band::Selected } else { Band::Plain },
                vec![
                    span(LABEL_AT, larp_core::i18n::text(label), tone),
                    span(VALUE_AT, larp_core::i18n::text(value), Tone::Value),
                    span(WHEN_AT, larp_core::i18n::text(when), Tone::Now),
                ],
            ));
            continue;
        }
        let opt = &s.opts[o];
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, setting_label(opt.def), label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((_, text, _)), _) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(
                    WHEN_AT,
                    larp_core::i18n::text("menu.when.env"),
                    Tone::Fixed,
                ));
            }
            (None, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.display_text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.display_text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        // A value longer than its column: the when-column gives way to it.
        if spans.iter().any(|sp| sp.column == VALUE_AT && larp_core::i18n::display_width(&sp.text) as u16 >= WHEN_AT - VALUE_AT) {
            spans.retain(|sp| sp.column != WHEN_AT);
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let special_row = list.get(at).copied().filter(|&o| special(o));
    let selected = list.get(at).filter(|&&o| !special(o)).map(|&o| &s.opts[o]);
    let mut about = match (selected, special_row) {
        (Some(o), _) => wrap(setting_about(o.def), (COLUMNS - 2) as usize),
        (None, Some(STYLE_ROW)) => wrap(larp_core::i18n::text("look.menu_style.about"), (COLUMNS - 2) as usize),
        (None, Some(EXPORT_ROW)) => wrap(&larp_core::i18n::format("look.share.export.about", &[&share::FILE_NAME]), (COLUMNS - 2) as usize),
        (None, Some(RECOMMEND_ROW)) => wrap(larp_core::i18n::text("recommend.row.about"), (COLUMNS - 2) as usize),
        (None, Some(_)) => wrap(larp_core::i18n::text("look.share.import.about"), (COLUMNS - 2) as usize),
        (None, None) => Vec::new(),
    };
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = match selected {
        Some(o) => match &o.env {
            Some((var, text, _)) => (
                larp_core::i18n::format("menu.effect.env", &[var, text]),
                Tone::Fixed,
                String::new(),
            ),
            None => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) {
                    Tone::Now
                } else {
                    Tone::Later
                };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    larp_core::i18n::format("menu.status.this_run", &[&o.display_text(o.running)])
                } else {
                    super::ours_status(o.def.target)
                };
                (file::when_localized(when), tone, running)
            }
        },
        None => (String::new(), Tone::Dim, String::new()),
    };
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                larp_core::i18n::text("menu.status.no_hooks"),
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    let hints = if s.menu.edit.is_some() {
        larp_core::i18n::text("menu.hints.edit")
    } else {
        larp_core::i18n::text("menu.hints.browse")
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel {
        columns: COLUMNS,
        rows,
    });
}

#[cfg(test)]
mod page_name_tests {
    use super::PAGE_NAMES;

    #[test]
    fn every_tab_name_is_a_message_the_locales_have() {
        for key in PAGE_NAMES {
            assert!(
                larp_core::i18n::lookup(key).is_some(),
                "{key} is in no locale"
            );
        }
    }
}

#[cfg(test)]
mod release_tests {
    use super::*;

    #[test]
    fn keys_still_down_after_the_dialog_keep_the_menu_waiting() {
        let t0 = Instant::now();
        let until = t0 + DIALOG_RELEASE;
        // Enter still down: the wait starts over from now.
        let later = t0 + DIALOG_RELEASE * 2;
        assert_eq!(release_step(until, later, true), Some(later + DIALOG_RELEASE));
        // Nothing down but the time is not up (focus may not be back yet).
        assert_eq!(release_step(until, t0 + Duration::from_millis(10), false), Some(until));
        // Up for the whole time: over.
        assert_eq!(release_step(until, until, false), None);
        // Bounded variant stops extending once SWALLOW_MAX elapses even if a key stays stuck.
        assert_eq!(
            release_step_bounded(t0, until, t0 + SWALLOW_MAX - Duration::from_millis(50), true),
            Some(t0 + SWALLOW_MAX)
        );
        assert_eq!(release_step_bounded(t0, until, t0 + SWALLOW_MAX, true), None);
    }
}

#[cfg(test)]
mod swallow_tests {
    use super::*;

    #[test]
    fn post_close_step_clears_swallow_on_release_and_reports_expiry_when_stuck() {
        let t0 = Instant::now();
        let mut sw = Some(Swallow::start(TOGGLE, 0x3, &[0x79], t0));
        // Held immediately after close: blocks title and keeps swallow armed.
        assert_eq!(post_close_step(&mut sw, TOGGLE, 0x3, &[0x79], t0 + Duration::from_millis(50)), (true, false));
        assert!(sw.is_some());
        // Released cleanly: unblocks title, clears swallow, no expiry warning.
        assert_eq!(post_close_step(&mut sw, 0, 0, &[], t0 + Duration::from_millis(80)), (false, false));
        assert!(sw.is_none());
        // Subsequent polls with no swallow stay unblocked.
        assert_eq!(post_close_step(&mut sw, 0, 0, &[b'W'], t0 + Duration::from_millis(100)), (false, false));

        // Stuck key hitting SWALLOW_MAX: unblocks title, clears swallow, signals expiry.
        let mut stuck = Some(Swallow::start(TOGGLE, 0, &[0x79], t0));
        assert_eq!(post_close_step(&mut stuck, TOGGLE, 0, &[0x79], t0 + SWALLOW_MAX), (false, true));
        assert!(stuck.is_none());
    }

    #[test]
    fn closing_swallow_ignores_unrelated_keys_and_analog_drift() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(20);
        // Closed via Esc (0x1B) or gamepad B (bit 0x8):
        let sw = Swallow::start(BACK, 0x8, &[0x1B], t0);
        assert!(sw.active(BACK, 0x8, &[0x1B], t1));
        assert!(sw.active(0, 0x8, &[], t1));
        assert!(sw.active(0, 0, &[0x1B], t1));
        // Once closing inputs are released, unrelated movement keys, other
        // buttons, or analog stick drift (which does not set pad_buttons)
        // must not keep input blocked (#1254).
        assert!(!sw.active(0, 0, &[b'W'], t1));
        assert!(!sw.active(0, 0x4, &[], t1));
        assert!(!sw.active(0, 0, &[], t1));
    }

    #[test]
    fn closing_swallow_holds_controller_chord_until_both_buttons_release() {
        const VIEW: u32 = 0x2;
        const MENU: u32 = 0x1;
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(20);
        let sw = Swallow::start(TOGGLE, VIEW | MENU, &[], t0);
        // Releasing View while Menu is still held keeps swallowing Menu so Pause does not leak.
        assert!(sw.active(0, MENU, &[], t1));
        // Once both buttons release, input resumes immediately.
        assert!(!sw.active(0, 0, &[], t1));
    }

    #[test]
    fn closing_swallow_keeps_slow_one_second_chord_swallowed_until_release_or_cap() {
        const VIEW: u32 = 0x2;
        const MENU: u32 = 0x1;
        let t0 = Instant::now();
        let sw = Swallow::start(TOGGLE, VIEW | MENU, &[], t0);
        let at_1s = t0 + Duration::from_secs(1);
        // Holding View+Menu for ~1 s (or releasing Menu first while View is
        // still held) must remain swallowed so View does not leak and open the
        // world map right after closing F10.
        assert!(sw.active(TOGGLE, VIEW | MENU, &[], at_1s));
        assert!(sw.active(0, VIEW, &[], at_1s));
        // Releasing the chord resumes title input immediately.
        assert!(!sw.active(0, 0, &[], at_1s + Duration::from_millis(50)));
        // If the chord stays held through the 2 s safety cap, input resumes at the cap.
        assert!(!sw.active(TOGGLE, VIEW | MENU, &[], t0 + SWALLOW_MAX));
    }

    #[test]
    fn closing_swallow_expires_at_deadline_even_if_key_stays_stuck() {
        let t0 = Instant::now();
        let sw = Swallow::start(TOGGLE, 0, &[0x79], t0);
        assert!(sw.active(TOGGLE, 0, &[0x79], t0 + Duration::from_secs(1)));
        assert!(!sw.active(TOGGLE, 0, &[0x79], t0 + SWALLOW_MAX));
    }
}

#[cfg(test)]
mod dialog_cap_tests {
    use super::*;

    fn install(menu: Menu) {
        *super::super::state() = Some(super::super::State {
            path: std::path::PathBuf::new(),
            file: super::super::file::File::parse(""),
            opts: vec![],
            menu,
            manager: None,
            live: false,
            applied: false,
        });
    }

    fn take_state() -> super::super::State {
        let s = super::super::state().take().expect("the installed state");
        super::super::set_menu_open(false);
        s
    }

    /// The wait after the dialog ends at its cap while a key is still down:
    /// that key was never released, so the polls after it must not read it as
    /// a new press.
    #[test]
    fn a_key_still_held_when_the_dialog_wait_hits_its_cap_does_not_fire() {
        let _held = super::super::test_globals();
        for (action, vks) in [(TOGGLE, &[0x79u8][..]), (CONFIRM, &[0x0Du8][..])] {
            let mut menu = Menu::default();
            let now = Instant::now();
            let started = now - SWALLOW_MAX - Duration::from_millis(1);
            menu.dialog_release = Some((started, now));
            menu.held = action;
            install(menu);
            // Past the cap on the first poll, the key down through both.
            input_with_state(action, 0, vks);
            input_with_state(action, 0, vks);
            let s = take_state();
            assert_eq!(s.menu.held, action, "a held key was forgotten");
            assert!(!s.menu.open, "a held key opened the menu: {action:#x}");
            assert!(s.menu.dialog_release.is_none());
        }
    }

    #[test]
    fn f10_debug_parser_defaults_off_and_accepts_truthy_values() {
        assert!(!parse_f10_debug(None));
        assert!(!parse_f10_debug(Some("")));
        assert!(!parse_f10_debug(Some("0")));
        assert!(!parse_f10_debug(Some("off")));
        assert!(!parse_f10_debug(Some("false")));
        assert!(parse_f10_debug(Some("1")));
        assert!(parse_f10_debug(Some("true")));
        assert!(parse_f10_debug(Some("ON")));
        assert!(parse_f10_debug(Some(" yes ")));
    }

    #[test]
    fn open_graphics_menu_absorbs_activating_press_and_passes_through_l1_r1_b() {
        let _held = super::super::test_globals();
        struct ResetF10;
        impl Drop for ResetF10 {
            fn drop(&mut self) {
                set_f10_debug_override_for_test(None);
            }
        }
        let _reset = ResetF10;
        set_f10_debug_override_for_test(Some(false));

        install(Menu::default());
        // With F10 debug disabled, TOGGLE must NOT open the menu.
        assert!(!input_with_state(TOGGLE, 0, &[0x79]));
        assert!(!is_open());

        // Native Settings -> Graphics hook calls open_graphics_menu().
        open_graphics_menu();
        assert!(is_open());

        // First poll while activating RB/E is still held must absorb it without closing.
        assert!(input_with_state(NEXT_PAGE, 0, &[0x45]));
        assert!(is_open());
        // Still held on second poll: stays open.
        assert!(input_with_state(NEXT_PAGE, 0, &[0x45]));
        assert!(is_open());
        // Release RB/E.
        assert!(input_with_state(0, 0, &[]));
        assert!(is_open());

        // Fresh R1/E press closes overlay WITHOUT swallowing and reports NextTab handoff.
        assert_eq!(
            input_with_outcome(NEXT_PAGE, 0, &[0x45]),
            PollOutcome { blocked: false, handoff: Some(InTabHandoff::NextTab) }
        );
        assert!(!is_open());
        assert!(super::super::state().as_ref().unwrap().menu.swallow.is_none());

        // Reopen, release, then fresh L1/Q press closes WITHOUT swallowing and reports PrevTab handoff.
        open_graphics_menu();
        assert!(is_open());
        assert!(input_with_state(0, 0, &[]));
        assert_eq!(
            input_with_outcome(PREV_PAGE, 0, &[0x51]),
            PollOutcome { blocked: false, handoff: Some(InTabHandoff::PrevTab) }
        );
        assert!(!is_open());

        // Reopen with sub-modal `ask_reset = true`: B/Esc cancels sub-modal and stays open & swallowed.
        open_graphics_menu();
        assert!(input_with_state(0, 0, &[]));
        super::super::state().as_mut().unwrap().menu.look.ask_reset = true;
        assert_eq!(
            input_with_outcome(BACK, 0x8, &[0x1B]),
            PollOutcome { blocked: true, handoff: None }
        );
        assert!(is_open());
        assert!(!super::super::state().as_ref().unwrap().menu.look.ask_reset);
        assert!(input_with_state(0, 0, &[]));

        // Top-level B/Esc in native in-tab mode closes WITHOUT swallowing and reports Back handoff.
        assert_eq!(
            input_with_outcome(BACK, 0, &[0x1B]),
            PollOutcome { blocked: false, handoff: Some(InTabHandoff::Back) }
        );
        assert!(!is_open());

        // External `close_graphics_menu()` (from CSettingsScreen::Shutdown or switching tab) closes cleanly.
        open_graphics_menu();
        assert!(is_open());
        close_graphics_menu();
        assert!(!is_open());

        let s = take_state();
        assert!(s.menu.swallow.is_none());
    }

    fn install_with_settings(ini_path: std::path::PathBuf) -> (usize, usize) {
        let text = if ini_path.as_os_str().is_empty() {
            String::new()
        } else {
            std::fs::read_to_string(&ini_path).unwrap_or_default()
        };
        let mut opts: Vec<super::super::Opt> = super::super::SETTINGS
            .iter()
            .map(|def| super::super::Opt {
                def,
                wanted: None,
                running: None,
                queued: None,
                title: None,
                env: None,
            })
            .collect();
        let res_idx = opts.iter().position(|o| o.def.key == "resolution").unwrap();
        let gamma_idx = opts.iter().position(|o| o.def.key == "gamma").unwrap();
        let p1080 = opts[res_idx].def.choices.iter().position(|c| c.text == "1920x1080");
        let g15 = opts[gamma_idx].def.choices.iter().position(|c| c.text == "15");
        opts[res_idx].wanted = p1080;
        opts[res_idx].running = p1080;
        opts[gamma_idx].wanted = g15;
        opts[gamma_idx].running = g15;
        *super::super::state() = Some(super::super::State {
            path: ini_path,
            file: super::super::file::File::parse(&text),
            opts,
            menu: Menu::default(),
            manager: None,
            live: true,
            applied: true,
        });
        (res_idx, gamma_idx)
    }

    #[test]
    fn landing_settings_absorbs_held_y_and_closes_cleanly_without_restart_edits() {
        let _held = super::super::test_globals();
        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                set_f10_debug_override_for_test(None);
                let _ = super::super::state().take();
                super::super::set_menu_open(false);
            }
        }
        let _cleanup = Cleanup;
        set_f10_debug_override_for_test(Some(false));

        let _ = install_with_settings(std::path::PathBuf::new());
        open_landing_settings_menu();
        assert!(is_open());
        {
            let guard = super::super::state();
            let s = guard.as_ref().unwrap();
            assert!(!s.menu.in_tab);
            assert!(!s.menu.restart_modal_only);
            assert!(s.menu.restart_snapshot.is_some());
        }

        // Holding `[Y]` (RESET_ALL) on the first poll after Landing Screen activation
        // must be absorbed cleanly without popping up "Restore All Defaults?".
        assert!(input_with_state(RESET_ALL, 0, &[]));
        assert!(is_open());
        assert!(!super::super::state().as_ref().unwrap().menu.look.ask_reset);

        // Release and press BACK with no restart-required changes: closes cleanly with zero modal.
        assert!(input_with_state(0, 0, &[]));
        assert!(input_with_state(BACK, 0, &[0x1B]));
        assert!(!is_open());
        assert!(super::super::state().as_ref().unwrap().menu.look.restart_confirm.is_none());
    }

    #[test]
    fn standalone_restart_modal_session_flow_supports_discard_later_and_restart_now() {
        let _held = super::super::test_globals();
        let temp_dir = std::env::temp_dir().join(format!(
            "larp_menu_restart_modal_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let ini_path = temp_dir.join("settings.ini");

        struct Cleanup {
            dir: std::path::PathBuf,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                set_f10_debug_override_for_test(None);
                super::super::look::set_restart_test_hook(0);
                let _ = super::super::state().take();
                super::super::set_menu_open(false);
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }
        let _cleanup = Cleanup { dir: temp_dir.clone() };
        set_f10_debug_override_for_test(Some(false));

        std::fs::write(&ini_path, "resolution = 1920x1080\ngamma = 15\n").unwrap();
        let (res_idx, gamma_idx) = install_with_settings(ini_path.clone());
        let orig_res_menu_idx = {
            let g = super::super::state();
            index(g.as_ref().unwrap().opts[res_idx].wanted)
        };
        let p4k_menu_idx = {
            let g = super::super::state();
            let pos = g.as_ref().unwrap().opts[res_idx]
                .def
                .choices
                .iter()
                .position(|c| c.text == "3840x2160")
                .unwrap();
            pos + 1
        };
        let g20_menu_idx = {
            let g = super::super::state();
            let pos = g.as_ref().unwrap().opts[gamma_idx]
                .def
                .choices
                .iter()
                .position(|c| c.text == "20")
                .unwrap();
            pos + 1
        };

        // 1. Native Settings OnEnter snapshots options; When::Now-only edit does not trigger modal.
        begin_native_settings_session();
        assert!(!has_pending_restart_changes());
        let _ = super::super::set_aaa_option_by_index("gamma", g20_menu_idx);
        assert!(!has_pending_restart_changes());

        // 2. Changing and reverting a When::Start option does not trigger modal.
        let _ = super::super::set_aaa_option_by_index("resolution", p4k_menu_idx);
        assert!(has_pending_restart_changes());
        let _ = super::super::set_aaa_option_by_index("resolution", orig_res_menu_idx);
        assert!(!has_pending_restart_changes());

        // 3. Changing resolution and closing native Settings opens standalone modal;
        //    held BACK is absorbed; DOWN x2 -> Discard Changes reverts resolution only.
        let _ = super::super::set_aaa_option_by_index("resolution", p4k_menu_idx);
        assert!(has_pending_restart_changes());
        open_restart_confirm_modal();
        assert!(is_open());
        assert!(super::super::state().as_ref().unwrap().menu.restart_modal_only);
        assert_eq!(
            super::super::state().as_ref().unwrap().menu.look.restart_confirm,
            Some(super::super::look::RestartChoice::RestartNow)
        );
        // Held BACK from closing CSettingsScreen is absorbed cleanly on frame 1.
        assert!(input_with_state(BACK, 0, &[0x1B]));
        assert!(is_open());
        assert!(input_with_state(0, 0, &[]));
        // DOWN advances RestartNow -> RestartLater -> DiscardChanges (independent of EN/AR RTL).
        assert!(input_with_state(DOWN, 0, &[]));
        assert!(input_with_state(0, 0, &[]));
        assert!(input_with_state(DOWN, 0, &[]));
        assert!(input_with_state(0, 0, &[]));
        assert_eq!(
            super::super::state().as_ref().unwrap().menu.look.restart_confirm,
            Some(super::super::look::RestartChoice::DiscardChanges)
        );
        assert!(input_with_state(CONFIRM, 0, &[0x0D]));
        assert!(!is_open());
        assert!(!has_pending_restart_changes());
        assert_eq!(
            index(super::super::state().as_ref().unwrap().opts[res_idx].wanted),
            orig_res_menu_idx
        );
        assert_eq!(
            index(super::super::state().as_ref().unwrap().opts[gamma_idx].wanted),
            g20_menu_idx
        );
        let disk = std::fs::read_to_string(&ini_path).unwrap();
        assert!(disk.contains("resolution = 1920x1080"), "{disk}");
        assert!(disk.contains("gamma = 20"), "{disk}");

        // 4. Fresh BACK on standalone modal behaves safely as Restart Later (keeps saved settings).
        begin_native_settings_session();
        let _ = super::super::set_aaa_option_by_index("resolution", p4k_menu_idx);
        open_restart_confirm_modal();
        assert!(input_with_state(0, 0, &[]));
        assert!(input_with_state(BACK, 0, &[0x1B]));
        assert!(!is_open());
        assert!(!has_pending_restart_changes());
        let disk = std::fs::read_to_string(&ini_path).unwrap();
        assert!(disk.contains("resolution = 3840x2160"), "{disk}");

        // 5. Restart Now flushes settings.ini, invokes restart hook, and closes cleanly.
        begin_native_settings_session();
        let _ = super::super::set_aaa_option_by_index("resolution", orig_res_menu_idx);
        open_restart_confirm_modal();
        assert!(input_with_state(0, 0, &[]));
        super::super::look::set_restart_test_hook(1);
        assert!(input_with_state(CONFIRM, 0, &[0x0D]));
        assert_eq!(super::super::look::restart_test_hook_state(), 2);
        assert!(!is_open());
        assert!(!has_pending_restart_changes());
        let disk = std::fs::read_to_string(&ini_path).unwrap();
        assert!(disk.contains("resolution = 1920x1080"), "{disk}");

        clear_restart_session();
        assert!(!has_pending_restart_changes());
    }
}
