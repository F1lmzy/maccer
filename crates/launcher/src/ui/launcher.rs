use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::config::KeybindsConfig;
use crate::core::{
    Action, ActionId, ActionOutcome, CancellationToken, HistoryStore, Item, ItemId, Preview,
    ProviderId, SearchCoordinator, UsageEvent,
};
use anyhow::{Context as _, Result};
use gpui::{
    Animation, AnimationExt, App, Bounds, Context, Entity, FocusHandle, Focusable, KeyBinding,
    PathBuilder, Point, Render, ScrollHandle, ScrollStrategy, Subscription,
    UniformListScrollHandle, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, actions, canvas, div, point, prelude::*, size, uniform_list,
};

use crate::ui::{
    keycaps::{self},
    px,
    row_meta::{self, meta_column_width, row_meta},
    search_input::{self, SearchInput, SearchInputEvent},
    state::{
        EscapeResult, LauncherState, MAX_VISIBLE_RESULTS, Screen, result_limit,
        selected_result_index, should_apply_activation, should_hide_after_deactivation,
        visible_result_count,
    },
    theme::{Theme, theme},
};

actions!(
    launcher,
    [
        MoveUp,
        MoveDown,
        Confirm,
        OpenActions,
        ProviderPicker,
        NextAction,
        CopyOutput,
        TogglePreview,
        Quit,
        Escape,
        ToggleAgents,
        OpenInApp,
        CloseAgent,
        ScrollPreviewUp,
        ScrollPreviewDown
    ]
);

const WINDOW_W: f32 = 750.;
const WINDOW_W_MIN: f32 = 600.;
const WINDOW_W_MAX: f32 = 1200.;
const WINDOW_H: f32 = 474.;
const WINDOW_RADIUS: f32 = 12.;
const BORDER: f32 = 1.;
const HEADER_H: f32 = 50.;
const FOOTER_H: f32 = 40.;
const ROW_H: f32 = 34.;
const ROW_RADIUS: f32 = 8.;
const ROW_X: f32 = 8.;
const ICON: f32 = 25.5;
const ICON_X: f32 = 12.;
const TITLE_X: f32 = 43.5;
const TEXT_ONLY_X: f32 = 14.;
const BODY_H: f32 = 384.;
const PREVIEW_WIDTH: f32 = 280.;
const MENU_W: f32 = 320.;
const MENU_ROW_H: f32 = 34.;
const MENU_PAD: f32 = 4.;
const MENU_MAX_ROWS: usize = 7;
/// Filmstrip geometry: exactly five frames — one focused, two shrinking on each
/// side — butt-joined with no gaps so the row reads as one continuous strip, and
/// as wide as the window so the last frame on each side ends at the edge. The
/// band keeps 16 of air above and below the tallest frame, so the focused frame
/// never touches the search rule or the footer.
struct StripGeometry {
    /// Height of the tallest (focused) frame.
    frame_h: f32,
    /// Frame width, height and centre offset by distance from the focused frame.
    /// Offset 0 is the focused frame; neighbouring frames start exactly where the
    /// previous one ends, which is what removes the gaps.
    slot_w: [f32; 3],
    slot_h: [f32; 3],
    slot_cx: [f32; 3],
    /// How much of a wallpaper survives at distance. Palette cards keep their
    /// dots legible at every distance, so they use 1.
    bright: [f32; 3],
}
const STRIP_INSET: f32 = 16.;
/// Window height = 50 header + band + 40 footer.
const STRIP_CHROME: f32 = HEADER_H + FOOTER_H;
const WALLPAPER_STRIP: StripGeometry = StripGeometry {
    frame_h: 226.,
    slot_w: [320., 190., 142.],
    slot_h: [226., 160., 120.],
    slot_cx: [0., 255., 421.],
    bright: [1., 0.72, 0.52],
};
const THEME_STRIP: StripGeometry = StripGeometry {
    frame_h: 176.,
    slot_w: [248., 146., 110.],
    slot_h: [176., 124., 92.],
    slot_cx: [0., 197., 325.],
    bright: [1., 1., 1.],
};
/// Palette card metrics by distance. Kept here rather than inside the tile so
/// every frame lands its dots on the same line of the band.
const THEME_DOTS: [f32; 3] = [12., 8., 6.];
const THEME_DOT_GAP: [f32; 3] = [8., 4., 4.];
const THEME_DOTS_TOP: [f32; 3] = [72., 48., 32.];
const THEME_NAME: [f32; 3] = [13., 11., 11.];
const THEME_NAME_BOTTOM: [f32; 3] = [32., 24., 24.];
const THEME_NAME_PAD: [f32; 3] = [16., 12., 12.];

impl StripGeometry {
    /// The strip is exactly as wide as its frames: 984 for wallpapers, 760 for
    /// palette cards.
    fn width(&self) -> f32 {
        let last = self.slot_w.len() - 1;
        2. * self.slot_cx[last] + self.slot_w[last]
    }
    fn band(&self) -> f32 {
        self.frame_h + STRIP_INSET * 2.
    }
    fn window_height(&self) -> f32 {
        self.band() + STRIP_CHROME
    }
}
/// Only the two frames on each side of the focused one are drawn.
const FILMSTRIP_WINDOW: f32 = 2.;
/// Wallpaper thumbnails held as decoded images before the oldest is dropped.
const MAX_PREVIEW_CACHE: usize = 32;
/// Frame time constant for the strip chase. Same feel as the reference.
const FILMSTRIP_CHASE: f32 = 0.07;
const MAX_ICON_LOADS: usize = 4;
const MAX_SERVICE_ICON_CACHE: usize = 256;
/// The in-flight action loader: a 12pt arc with the caret's stroke weight,
/// turning once per 0.9 s. Linear, so the loop seam lands on itself.
const SPINNER_SIZE: f32 = 12.;
const SPINNER_STROKE: f32 = 1.5;
const SPINNER_PERIOD: std::time::Duration = std::time::Duration::from_millis(900);
/// The launcher grows while the native web preview covers the body.
const WEB_PREVIEW_HEIGHT: f32 = 560.;
/// Delay between asking the paste target to activate and sending Command-V.
const PASTE_DELAY_MS: u64 = 100;

/// Native operations used to paste into another application. Tests replace
/// these so they never touch the system clipboard or synthesize keystrokes.
type FrontmostFn = Arc<dyn Fn() -> Option<i32> + Send + Sync>;
type PrepareFn = Arc<dyn Fn(&str, i32) -> Result<()> + Send + Sync>;
type SendFn = Arc<dyn Fn(i32) -> Result<()> + Send + Sync>;

struct PasteBackend {
    frontmost: FrontmostFn,
    prepare: PrepareFn,
    send: SendFn,
}

impl Default for PasteBackend {
    fn default() -> Self {
        Self {
            frontmost: Arc::new(crate::macos::clipboard::frontmost_application_pid),
            prepare: Arc::new(crate::macos::clipboard::prepare_paste),
            send: Arc::new(crate::macos::clipboard::send_paste),
        }
    }
}

pub struct LauncherOptions {
    pub width: f32,
    pub max_results: usize,
    pub web: WebPreviewOptions,
    /// Show the leading 25.5 pt icon/symbol slot on result rows.
    pub show_icons: bool,
    /// Shared Rex handle when `[extensions.rex].enabled` is true.
    pub rex: Option<crate::rex::RexHandle>,
    /// Configurable keybind lists for agent rows and the message prompt.
    pub keybinds: KeybindsConfig,
}

impl Default for LauncherOptions {
    fn default() -> Self {
        Self {
            width: WINDOW_W,
            max_results: 50,
            web: WebPreviewOptions::default(),
            show_icons: true,
            rex: None,
            keybinds: KeybindsConfig::default(),
        }
    }
}

/// How the launcher uses the native `WKWebView` panel.
#[derive(Clone, Debug)]
pub struct WebPreviewOptions {
    /// Open web results in the native panel instead of the default browser.
    pub inline: bool,
    /// Create the view and load `about:blank` while the selection is a web
    /// result. This removes WebKit process start-up from the frame where the
    /// user presses Enter and costs its resident memory only while a web
    /// result is selected. See `docs/web-preview-performance.md`.
    pub prewarm: bool,
    /// How long a hidden page is kept before its document is released. Zero
    /// keeps the document until the launcher exits.
    pub idle_release: std::time::Duration,
}

impl Default for WebPreviewOptions {
    fn default() -> Self {
        Self {
            inline: true,
            prewarm: true,
            idle_release: std::time::Duration::from_secs(300),
        }
    }
}

impl WebPreviewOptions {
    /// Prewarming earns its memory only when the selected row publishes a web
    /// page the user is about to open. App, file and clipboard selections never
    /// start WebKit, and no provider name is involved.
    pub fn should_prewarm(&self, selected: Option<&Item>) -> bool {
        self.inline && self.prewarm && selected.is_some_and(|item| web_link_url(item).is_some())
    }
}

/// A provider-published field waiting for the user before its action may run.
///
/// The item and action travel with the field so the collected value returns to
/// exactly the action that asked for it, and nothing is sent while the dialog
/// is open.
/// One row of the action panel: an action and the subject it runs against. A
/// scope command's subject is the provider's own identity for it, so choosing
/// one never runs against whatever happens to be selected.
#[derive(Clone, Debug)]
struct LauncherAction {
    item: Item,
    action: Action,
}

struct PendingInput {
    item: Item,
    action: Action,
    field: crate::ui::service_backend::ServiceActionInput,
    /// Chosen option for a select field; always 0 for text.
    index: usize,
}

/// The live message prompt opened by activating an agent row.
#[derive(Clone)]
struct RexPrompt {
    terminal: crate::rex::Terminal,
    app: String,
    place: String,
    status: String,
    /// 0 = send row when text is present, otherwise show row; 1 = show row
    /// when the send row is visible.
    selected: usize,
}

#[derive(Clone, Copy)]
struct RexColors {
    working: gpui::Hsla,
    self_modify: gpui::Hsla,
    finished_agent: gpui::Hsla,
    blocked_agent: gpui::Hsla,
}

impl RexColors {
    fn from_handle(handle: Option<&crate::rex::RexHandle>, fallback: &Theme) -> Self {
        let parse = |value: &str, default: gpui::Hsla| {
            crate::ui::theme::parse_color(value).unwrap_or(default)
        };
        match handle {
            Some(handle) => {
                let a = &handle.settings().appearance;
                Self {
                    working: parse(&a.working, fallback.accent),
                    self_modify: parse(&a.self_modify, fallback.accent),
                    finished_agent: parse(&a.finished_agent, fallback.accent),
                    blocked_agent: parse(&a.blocked_agent, fallback.error),
                }
            }
            None => Self {
                working: parse("#dbbc7f", fallback.accent),
                self_modify: parse("#d699b6", fallback.accent),
                finished_agent: parse("#7fbbb3", fallback.accent),
                blocked_agent: parse("#e67e80", fallback.error),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum RexPromptAction {
    Send,
    Show,
}

#[derive(Clone)]
struct RexPromptRow {
    id: &'static str,
    title: String,
    symbol: &'static str,
    meta: Option<String>,
    action: RexPromptAction,
}

fn rex_prompt_rows(prompt: &RexPrompt, text: &str) -> Vec<RexPromptRow> {
    let mut rows = Vec::new();
    if !text.trim().is_empty() {
        rows.push(RexPromptRow {
            id: "send",
            title: format!("Send to {}: {}", prompt.app, text.trim()),
            symbol: "paperplane",
            meta: None,
            action: RexPromptAction::Send,
        });
    }
    rows.push(RexPromptRow {
        id: "show",
        title: format!("Show {} in Rex", prompt.app),
        symbol: "macwindow",
        meta: Some(prompt.status.clone()),
        action: RexPromptAction::Show,
    });
    rows
}

/// Translate Raymarch-style keybind strings (`cmd+return`, `ctrl+a`) into the
/// keystroke syntax GPUI parses on macOS (`cmd-enter`, `ctrl-a`).
fn gpui_keybind(binding: &str) -> Option<String> {
    let binding = binding.trim();
    if binding.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = binding
        .split(['+', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| match part.to_lowercase().as_str() {
            "cmd" | "command" | "super" => "cmd".into(),
            "ctrl" | "control" => "ctrl".into(),
            "alt" | "option" | "opt" => "alt".into(),
            "return" | "enter" => "enter".into(),
            "space" => "space".into(),
            "esc" | "escape" => "escape".into(),
            other => other.to_owned(),
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    // Modifiers come before the key in GPUI keystrokes.
    let key = parts.pop().unwrap();
    parts.push(key);
    Some(parts.join("-"))
}

pub struct Launcher {
    coordinator: Option<Arc<SearchCoordinator>>,
    history: Option<Arc<HistoryStore>>,
    service: Option<crate::ui::service_backend::ServiceBackend>,
    options: LauncherOptions,
    focus_handle: FocusHandle,
    search_input: Entity<SearchInput>,
    /// The actions overlay's filter field. It only owns focus while the
    /// overlay is open; the main search caret stops blinking while it does.
    actions_input: Entity<SearchInput>,
    actions_query: String,
    /// The text field a provider-published `text` input is typed into. It is
    /// only focused and painted while a dialog is pending.
    dialog_input: Entity<SearchInput>,
    /// The provider dialog currently waiting for the user, if any.
    pending_input: Option<PendingInput>,
    /// True while the dialog's field owned the keyboard, so closing it hands
    /// typing back to the search field exactly once.
    dialog_was_focused: bool,
    /// True while the actions overlay's filter field owned the keyboard.
    actions_was_focused: bool,
    state: LauncherState,
    /// Last empty-query home snapshot. Reopening paints this immediately while
    /// a replacement is fetched, so the home list never flashes through the
    /// empty "Searching…" state.
    home_items: Option<Vec<Item>>,
    actions: Vec<LauncherAction>,
    action_item: Option<Item>,
    activation_serial: u64,
    activation_in_flight: Option<u64>,
    /// The (provider, item id, action id) the in-flight activation was
    /// launched from. The row that owns the wait carries the spinner, so
    /// a slow action reads as its own row working, not as a foreign
    /// panel. activation_in_flight stays the single source of truth for
    /// whether the view is still waiting; the anchor is dropped with it.
    activation_anchor: Option<(String, String, String)>,
    activation_cancellation: Option<CancellationToken>,
    search_cancellation: Option<CancellationToken>,
    error: Option<String>,
    output: Option<(String, String)>,
    output_scroll: ScrollHandle,
    list_scroll: UniformListScrollHandle,
    activation_subscription: Option<Subscription>,
    was_active: bool,
    /// Vertical distance in screen points from the active display's top edge.
    /// Set when the popup is centered on show and preserved while switching
    /// menus, so the top does not move while height changes.
    fixed_top_offset: Option<f32>,
    preview_key: Option<(String, String, u64)>,
    preview: Option<Preview>,
    preview_image: Option<Arc<gpui::RenderImage>>,
    preview_images: crate::ui::preview_image::PreviewImageCache,
    preview_loading_visible: bool,
    preview_cancellation: Option<CancellationToken>,
    preview_started: Option<std::time::Instant>,
    preview_span: Option<tracing::Span>,
    preview_applied_at: Option<std::time::Instant>,
    preview_scroll: ScrollHandle,
    preview_enabled: bool,
    /// Active palette for this window. Starts as the embedded default and is
    /// replaced only by validated service state owned by this launcher.
    theme: Theme,
    /// Cached native SF Symbol renders keyed by (name, pixel size, rgb).
    symbol_cache: HashMap<(String, u32, [u8; 3]), Arc<gpui::RenderImage>>,
    /// Symbol cache keys with a rasterization task already in flight.
    symbol_loading: HashSet<(String, u32, [u8; 3])>,
    /// Symbol requests that produced no image; retried only after a theme or
    /// scale change clears the caches.
    symbol_failed: HashSet<(String, u32, [u8; 3])>,
    /// Pixel density the symbol cache was built for; a change clears it.
    symbol_scale: f32,
    /// A stale/missing service palette, kept apart from query and paste errors.
    theme_error: Option<String>,
    presentation_error: Option<String>,
    drag_start: Option<(Item, gpui::Point<gpui::Pixels>)>,
    icon_cache: HashMap<PathBuf, Arc<gpui::RenderImage>>,
    /// Decoded wallpaper thumbnails, keyed by `image://maccer-previews/` source.
    preview_cache: HashMap<PathBuf, Arc<gpui::RenderImage>>,
    /// Insertion order for `preview_cache`, so eviction drops the oldest
    /// thumbnail instead of an arbitrary one the strip may still be painting.
    preview_order: VecDeque<PathBuf>,
    /// Animated strip position chasing the selected index, and the pointer
    /// accumulators that turn wheel/trackpad deltas into single steps.
    filmstrip_pos: f32,
    /// Where the strip is heading, in continuous frames. Never wrapped, so
    /// stepping past either end keeps rotating the same way.
    filmstrip_target: f32,
    filmstrip_wheel: f32,
    icon_failed: HashSet<PathBuf>,
    /// Native calls are not interruptible. Keep at most four active across query
    /// changes, and never queue a second load for the same bundle.
    icon_loading: HashSet<PathBuf>,
    /// Actual viewport reported by the uniform list, tagged with its query.
    icon_viewport: Option<(u64, std::ops::Range<usize>)>,
    /// PID of the application that was frontmost before the launcher opened.
    paste_target: Option<i32>,
    /// A post-dismissal failure must survive ordinary search updates on reopen.
    paste_error: Option<String>,
    /// Pending delayed Command-V. Cancelled when the launcher reopens or the
    /// query changes so it can never paste into a later, unintended action.
    paste_cancellation: Option<CancellationToken>,
    paste_backend: Option<PasteBackend>,
    /// Ask the window platform to hide the window. gpui's test platform does
    /// not implement `Platform::hide`, so tests set this to false to exercise
    /// the rest of the hide path without the unsupported call.
    hide_window: bool,
    /// Native AppKit host captured from the GPUI window. The web view itself
    /// is created lazily so ordinary searches never load WebKit.
    web_host: Option<crate::macos::WebHost>,
    web_preview: Option<crate::macos::WebPreview>,
    /// The pending idle release; dropping it cancels the release.
    web_preview_idle: Option<gpui::Task<()>>,
    rex_prompt: Option<RexPrompt>,
    rex_output: Option<String>,
    rex_output_generation: u64,
    rex_output_scroll: ScrollHandle,
    rex_status: Option<String>,
}

pub fn open_launcher(
    coordinator: Arc<SearchCoordinator>,
    history: Arc<HistoryStore>,
    options: LauncherOptions,
    cx: &mut App,
) -> Result<WindowHandle<Launcher>> {
    open_launcher_backend(Some(coordinator), Some(history), None, options, cx)
}

/// Open a presentation-only client for an already-running service.
/// Connection failures arrive asynchronously and appear in the launcher.
/// No embedded backend, service startup, fallback or automatic retry is performed.
pub fn open_service_launcher(
    socket: &std::path::Path,
    options: LauncherOptions,
    cx: &mut App,
) -> Result<WindowHandle<Launcher>> {
    let service = crate::ui::service_backend::ServiceBackend::connect(socket)?;
    open_launcher_backend(None, None, Some(service), options, cx)
}

fn open_launcher_backend(
    coordinator: Option<Arc<SearchCoordinator>>,
    history: Option<Arc<HistoryStore>>,
    service: Option<crate::ui::service_backend::ServiceBackend>,
    options: LauncherOptions,
    cx: &mut App,
) -> Result<WindowHandle<Launcher>> {
    let keybinds = options.keybinds.clone();
    search_input::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("down", MoveDown, Some("Launcher")),
        KeyBinding::new("ctrl-n", MoveDown, Some("Launcher")),
        KeyBinding::new("up", MoveUp, Some("Launcher")),
        KeyBinding::new("ctrl-p", MoveUp, Some("Launcher")),
        // The search field owns plain left/right for the caret, so the
        // filmstrip steps with alt-arrows as well as up/down.
        KeyBinding::new("alt-left", MoveUp, Some("Launcher")),
        KeyBinding::new("alt-right", MoveDown, Some("Launcher")),
        // The wallpaper strip reads left/right as "previous/next wallpaper".
        // The input node swaps to this deeper context only in strip mode, so
        // the caret keeps the plain arrows everywhere else.
        KeyBinding::new("left", MoveUp, Some("Filmstrip")),
        KeyBinding::new("right", MoveDown, Some("Filmstrip")),
        KeyBinding::new("enter", Confirm, Some("Launcher")),
        KeyBinding::new("cmd-k", OpenActions, Some("Launcher")),
        KeyBinding::new("cmd-p", ProviderPicker, Some("Launcher")),
        KeyBinding::new("tab", NextAction, Some("Launcher")),
        KeyBinding::new("escape", Escape, Some("Launcher")),
        KeyBinding::new("cmd-c", CopyOutput, Some("LauncherOutput")),
        KeyBinding::new("cmd-shift-p", TogglePreview, Some("Launcher")),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
    let mut extra_bindings = Vec::new();
    for key in &keybinds.toggle_agents {
        if let Some(key) = gpui_keybind(key) {
            extra_bindings.push(KeyBinding::new(&key, ToggleAgents, Some("Launcher")));
        }
    }
    for key in &keybinds.open_in_app {
        if let Some(key) = gpui_keybind(key) {
            extra_bindings.push(KeyBinding::new(&key, OpenInApp, Some("Launcher")));
        }
    }
    for key in &keybinds.close_agent {
        if let Some(key) = gpui_keybind(key) {
            extra_bindings.push(KeyBinding::new(&key, CloseAgent, Some("Launcher")));
        }
    }
    for key in &keybinds.scroll_up {
        if let Some(key) = gpui_keybind(key) {
            extra_bindings.push(KeyBinding::new(&key, ScrollPreviewUp, Some("Launcher")));
        }
    }
    for key in &keybinds.scroll_down {
        if let Some(key) = gpui_keybind(key) {
            extra_bindings.push(KeyBinding::new(&key, ScrollPreviewDown, Some("Launcher")));
        }
    }
    cx.bind_keys(extra_bindings);
    cx.on_action(|_: &Quit, cx| cx.quit());
    let base_width = options.width.clamp(WINDOW_W_MIN, WINDOW_W_MAX);
    let display_bounds = cx
        .primary_display()
        .map(|display| display.bounds())
        .unwrap_or_else(|| {
            Bounds::new(
                point(gpui::px(0.), gpui::px(0.)),
                size(gpui::px(1920.), gpui::px(1080.)),
            )
        });
    let bounds = centered_bounds(display_bounds, base_width, WINDOW_H);
    let paste_backend = coordinator.as_ref().map(|_| PasteBackend::default());
    let service_mode = service.is_some();
    let (input_tx, input_rx) = async_channel::unbounded();
    let (actions_tx, actions_rx) = async_channel::unbounded();
    let window = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                // Transparent window backing with an opaque root so the 12 pt
                // corners and native shadow antialias without a blur or desktop
                // showing through the interior.
                window_background: WindowBackgroundAppearance::Transparent,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            move |_, cx| {
                let search_input = cx.new(|cx| SearchInput::new(cx, input_tx));
                let actions_input = cx.new(|cx| SearchInput::new(cx, actions_tx));
                // The dialog's field has its own channel; its events are not
                // used, because a value is read once on submit.
                let (dialog_tx, _dialog_rx) = async_channel::unbounded();
                let dialog_input = cx.new(|cx| SearchInput::new(cx, dialog_tx));
                actions_input.update(cx, |input, cx| {
                    input.set_placeholder("Search actions".into(), cx);
                    input.set_metrics(14., 16., 32., 16., cx);
                });
                dialog_input.update(cx, |input, cx| {
                    input.set_metrics(16., 19., 32., 20., cx);
                });
                let launcher = cx.new(|cx| Launcher {
                    coordinator,
                    history,
                    service,
                    options,
                    focus_handle: cx.focus_handle(),
                    search_input,
                    actions_input,
                    actions_query: String::new(),
                    dialog_input,
                    pending_input: None,
                    dialog_was_focused: false,
                    actions_was_focused: false,
                    state: LauncherState::default(),
                    home_items: None,
                    actions: vec![],
                    action_item: None,
                    activation_serial: 0,
                    activation_in_flight: None,
                    activation_anchor: None,
                    activation_cancellation: None,
                    search_cancellation: None,
                    error: None,
                    output: None,
                    output_scroll: ScrollHandle::new(),
                    list_scroll: UniformListScrollHandle::new(),
                    activation_subscription: None,
                    was_active: false,
                    fixed_top_offset: None,
                    preview_key: None,
                    preview: None,
                    preview_image: None,
                    preview_images: Default::default(),
                    preview_loading_visible: false,
                    preview_cancellation: None,
                    preview_started: None,
                    preview_span: None,
                    preview_applied_at: None,
                    preview_scroll: ScrollHandle::new(),
                    preview_enabled: true,
                    theme: theme(),
                    symbol_cache: HashMap::new(),
                    symbol_loading: HashSet::new(),
                    symbol_failed: HashSet::new(),
                    symbol_scale: 0.,
                    theme_error: None,
                    presentation_error: None,
                    drag_start: None,
                    icon_cache: HashMap::new(),
                    preview_cache: HashMap::new(),
                    preview_order: VecDeque::new(),
                    filmstrip_pos: 0.,
                    filmstrip_target: 0.,
                    filmstrip_wheel: 0.,
                    icon_failed: HashSet::new(),
                    icon_loading: HashSet::new(),
                    icon_viewport: None,
                    paste_target: None,
                    paste_error: None,
                    paste_cancellation: None,
                    paste_backend,
                    hide_window: true,
                    web_host: None,
                    web_preview: None,
                    web_preview_idle: None,
                    rex_prompt: None,
                    rex_output: None,
                    rex_output_generation: 0,
                    rex_output_scroll: ScrollHandle::new(),
                    rex_status: None,
                });
                let refresh = launcher.downgrade();
                let mut revisions: Vec<(String, u64)> = Vec::new();
                cx.spawn(async move |cx| {
                    loop {
                        gpui::Timer::after(std::time::Duration::from_millis(500)).await;
                        if refresh
                            .update(cx, |this, cx| {
                                let Some(coordinator) = &this.coordinator else {
                                    return;
                                };
                                let current: Vec<_> = coordinator
                                    .registry
                                    .descriptors()
                                    .iter()
                                    .filter_map(|d| {
                                        coordinator
                                            .registry
                                            .get(&d.id)
                                            .map(|p| (d.id.0.clone(), p.revision()))
                                    })
                                    .collect();
                                if current != revisions {
                                    revisions = current;
                                    if this.state.screen == Some(Screen::Search) {
                                        this.start_search(cx);
                                    }
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                let actions_weak = launcher.downgrade();
                cx.spawn(async move |cx| {
                    while let Ok(query) = actions_rx.recv().await {
                        let result = actions_weak.update(cx, |this, cx| {
                            if let SearchInputEvent::Changed(query) = query {
                                this.actions_query = query;
                                let visible = this.visible_action_indices();
                                this.state.action_index = visible.first().copied().unwrap_or(0);
                                cx.notify();
                            }
                        });
                        if result.is_err() {
                            break;
                        }
                    }
                })
                .detach();
                let weak = launcher.downgrade();
                cx.spawn(async move |cx| {
                    while let Ok(mut event) = input_rx.recv().await {
                        while let Ok(latest) = input_rx.try_recv() {
                            event = latest;
                        }
                        let result = weak.update(cx, |this, cx| {
                            match event {
                                SearchInputEvent::Changed(query) => {
                                    // The editor already holds this edit. Do not echo queued
                                    // text back and reset the caret or IME composition.
                                    if this.state.screen == Some(Screen::RexPrompt) {
                                        this.state.query = query;
                                        if let Some(prompt) = this.rex_prompt.as_mut() {
                                            let count =
                                                rex_prompt_rows(prompt, &this.state.query).len();
                                            prompt.selected =
                                                prompt.selected.min(count.saturating_sub(1));
                                        }
                                    } else {
                                        this.query_changed(query, cx);
                                        this.start_search(cx);
                                    }
                                }
                                // The strip is showing, so an arrow is a step through the
                                // wallpapers rather than a caret move.
                                SearchInputEvent::Navigate(delta) => {
                                    this.step_filmstrip(delta, cx);
                                }
                            }
                            cx.notify();
                        });
                        if result.is_err() {
                            break;
                        }
                    }
                })
                .detach();
                launcher
            },
        )
        .context("opening launcher window")?;
    window.update(cx, |launcher, window, app| {
        window.on_window_should_close(app, |_, _| false);
        launcher.activation_subscription = Some(app.observe_window_activation(
            window,
            |launcher, window, cx| {
                // Ignore initial inactive notifications. Once shown, the first deactivation
                // while logically open means the user switched to another window/app.
                let active = window.is_window_active();
                if active {
                    launcher.was_active = true;
                }
                if should_hide_after_deactivation(
                    launcher.was_active,
                    launcher.state.screen.is_some(),
                    active,
                ) {
                    launcher.hide(cx);
                }
            },
        ));
    })?;
    if service_mode {
        cx.spawn(async move |cx| {
            loop {
                gpui::Timer::after(std::time::Duration::from_millis(16)).await;
                let result = window.update(cx, |this, window, cx| {
                    this.poll_service_window(window, cx);
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
    Ok(window)
}

impl Launcher {
    fn poll_service_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_filmstrip_keys(cx);
        self.advance_filmstrip(cx);
        if !self.poll_service(cx) {
            return;
        }
        if self.state.screen.is_none() {
            self.show(window, cx);
        } else {
            // Re-present without discarding a query, staged consent or accepted action.
            cx.activate(true);
            window.activate_window();
            window.focus(&self.search_input.read(cx).focus_handle(cx));
        }
    }

    fn poll_service(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(service) = &self.service else {
            return false;
        };
        let mut present = false;
        let mut events = Vec::new();
        while let Some(event) = service.try_recv() {
            events.push(event);
        }
        for event in events {
            let request = event.get("request").and_then(serde_json::Value::as_u64);
            match event.get("type").and_then(serde_json::Value::as_str) {
                Some("present") => present = true,
                Some("presentationError") => {
                    self.presentation_error = event
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                    cx.notify();
                }
                Some("ready") => {
                    if let Some(service) = &mut self.service {
                        service.has_details = event
                            .get("itemDetails")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                    }
                }
                // Shared active palette. No request ID: it is independent of
                // searches, routes, selections and actions. An invalid or
                // missing palette keeps the last good colors.
                Some("themeState") => {
                    let Some(value) = event.get("state") else {
                        continue;
                    };
                    let Ok(state) =
                        serde_json::from_value::<crate::protocol::ThemeState>(value.clone())
                    else {
                        continue;
                    };
                    if state.validate().is_err() {
                        continue;
                    }
                    self.theme_error = state.error.as_ref().map(|error| error.message.clone());
                    if let Some(palette) = &state.palette {
                        let theme = Theme::from_palette(palette);
                        if theme != self.theme {
                            self.theme = theme.clone();
                            self.symbol_cache.clear();
                            self.symbol_loading.clear();
                            self.symbol_failed.clear();
                            crate::macos::symbols::clear_cache();
                            // Update even while hidden so a later show is correct.
                            self.search_input
                                .update(cx, |input, cx| input.set_theme(theme.clone(), cx));
                            self.dialog_input
                                .update(cx, |input, cx| input.set_theme(theme.clone(), cx));
                            self.actions_input
                                .update(cx, |input, cx| input.set_theme(theme, cx));
                        }
                    }
                    cx.notify();
                }
                Some("details")
                    if request == Some(self.state.generation)
                        && self.preview_enabled
                        && self.state.screen == Some(Screen::Search) =>
                {
                    if let Some((_, provider, id, content)) = self
                        .service
                        .as_mut()
                        .and_then(|service| service.apply_details(&event))
                    {
                        if !self
                            .state
                            .selection
                            .current(&self.state.items)
                            .is_some_and(|item| item.provider.0 == provider && item.id.0 == id)
                        {
                            continue;
                        }
                        let preview = crate::ui::service_preview::ServicePreview::from_event(
                            provider, id, &content,
                        );
                        for block in &preview.blocks {
                            let crate::ui::service_preview::ServicePreviewBlock::Image {
                                source: Some(source),
                                ..
                            } = block
                            else {
                                continue;
                            };
                            let token = source.rsplit('/').next().unwrap_or_default();
                            let is_preview = source.starts_with("image://maccer-previews/");
                            let Some(pixels) = self.service.as_ref().and_then(|service| {
                                if is_preview {
                                    service.preview(token)
                                } else {
                                    service.icon(token)
                                }
                            }) else {
                                continue;
                            };
                            let Some(image) =
                                crate::ui::preview_image::PreparedPreview::new(Preview::Pixels {
                                    bgra: pixels.bgra,
                                    width: pixels.width,
                                    height: pixels.height,
                                })
                                .ok()
                                .and_then(|prepared| prepared.image)
                            else {
                                continue;
                            };
                            let key = PathBuf::from(source);
                            if is_preview {
                                self.cache_preview(key, image);
                            } else {
                                self.cache_service_icon(key, image);
                            }
                        }
                        self.service.as_mut().unwrap().preview = Some(preview);
                        self.preview_loading_visible = false;
                        cx.notify();
                    }
                }
                Some("assetExpired")
                    if request == Some(self.state.generation)
                        && self.state.screen == Some(Screen::Search)
                        && self
                            .service
                            .as_ref()
                            .is_some_and(|service| service.search_request == request)
                        && self.activation_in_flight.is_none() =>
                {
                    self.clear_preview(cx);
                    let (next, result) = self.service.as_mut().unwrap().refresh(request.unwrap());
                    self.state.generation = next;
                    self.state.items.clear();
                    self.state.selection.reconcile(&self.state.items);
                    self.actions.clear();
                    self.state.searching = result.is_ok();
                    self.error = result.err();
                    cx.notify();
                }
                Some("results") if request == Some(self.state.generation) => {
                    let home_route = event
                        .get("route")
                        .and_then(|route| route.get("type"))
                        .and_then(serde_json::Value::as_str)
                        == Some("home");
                    if let Some((_, items)) = self
                        .service
                        .as_mut()
                        .and_then(|service| service.apply_results(&event))
                    {
                        let mut items = items;
                        let prepared_icons: Vec<_> = self
                            .service
                            .as_ref()
                            .map(|service| {
                                service
                                    .icon_sources
                                    .values()
                                    .filter_map(|source| {
                                        let pixels = service
                                            .icon(source.rsplit('/').next().unwrap_or_default())?;
                                        let image = crate::ui::preview_image::PreparedPreview::new(
                                            Preview::Pixels {
                                                bgra: pixels.bgra,
                                                width: pixels.width,
                                                height: pixels.height,
                                            },
                                        )
                                        .ok()?
                                        .image?;
                                        Some((PathBuf::from(source), image))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let prepared_previews: Vec<_> = self
                            .service
                            .as_ref()
                            .map(|service| {
                                service
                                    .preview_sources
                                    .values()
                                    // A source already painted is left alone. Rebuilding it
                                    // would copy every pixel buffer and allocate a fresh
                                    // render image on the UI thread for each keystroke.
                                    .filter(|source| {
                                        !self.preview_cache.contains_key(Path::new(source))
                                    })
                                    .filter_map(|source| {
                                        let pixels = service.preview(
                                            source.rsplit('/').next().unwrap_or_default(),
                                        )?;
                                        let image = crate::ui::preview_image::PreparedPreview::new(
                                            Preview::Pixels {
                                                bgra: pixels.bgra,
                                                width: pixels.width,
                                                height: pixels.height,
                                            },
                                        )
                                        .ok()?
                                        .image?;
                                        Some((PathBuf::from(source), image))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if let Some(service) = &mut self.service {
                            for (provider, id, source) in event
                                .get("items")
                                .and_then(serde_json::Value::as_array)
                                .into_iter()
                                .flatten()
                                .filter_map(|row| {
                                    Some((
                                        row.get("provider")?.as_str()?.to_owned(),
                                        row.get("id")?.as_str()?.to_owned(),
                                        row.get("iconSource")?.as_str()?.to_owned(),
                                    ))
                                })
                                .filter(|(_, _, source)| {
                                    source.starts_with("image://maccer-icons/")
                                })
                            {
                                service.icon_sources.insert((provider, id), source);
                            }
                        }
                        for (key, image) in prepared_icons {
                            self.cache_service_icon(key, image);
                        }
                        for (key, image) in prepared_previews {
                            self.cache_preview(key, image);
                        }
                        items.truncate(result_limit(self.options.max_results));
                        self.state.apply_results(self.state.generation, items);
                        self.state.searching = false;
                        if home_route && self.state.query.is_empty() {
                            self.home_items = Some(self.state.items.clone());
                        }
                        self.error = event
                            .get("errors")
                            .and_then(serde_json::Value::as_array)
                            .and_then(|errors| errors.first())
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned);
                        self.activation_in_flight = None;
                        self.pending_input = None;
                        self.refresh_actions();
                        self.keep_selection_visible();
                        self.maybe_prewarm_web(cx);
                        cx.notify();
                    }
                }
                Some("error") => {
                    let is_action = request.is_some_and(|request| {
                        self.service
                            .as_mut()
                            .is_some_and(|service| service.finish_action(request))
                    });
                    if request.is_none()
                        || request == Some(self.state.generation)
                        || self.activation_in_flight == request
                    {
                        self.error = event
                            .get("message")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned);
                        self.state.searching = false;
                        cx.notify();
                    }
                    if is_action && self.activation_in_flight == request {
                        self.activation_in_flight = None;
                    }
                }
                Some("outcome") => {
                    let is_action = request.is_some_and(|request| {
                        self.service
                            .as_mut()
                            .is_some_and(|service| service.finish_action(request))
                    });
                    let action_is_current = request.is_some_and(|request| {
                        is_action && service_action_is_current(self.activation_in_flight, request)
                    });
                    let is_home = request == Some(self.state.generation)
                        && event.get("kind").and_then(serde_json::Value::as_str)
                            == Some("setQuery");
                    if is_action && self.activation_in_flight == request {
                        self.activation_in_flight = None;
                    }
                    if !action_is_current && !is_home {
                        continue;
                    }
                    match event.get("kind").and_then(serde_json::Value::as_str) {
                        Some("close") => self.hide(cx),
                        Some("setQuery") => {
                            if let Some(route) = event.get("route")
                                && let Some(service) = &mut self.service
                            {
                                service.provider_scope =
                                    route.get("type").and_then(serde_json::Value::as_str)
                                        == Some("provider");
                            }
                            let query = event
                                .get("text")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            self.replace_query(query, cx);
                            self.start_search(cx);
                        }
                        Some("keepOpen") => {
                            self.error = event
                                .get("text")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        }
                        Some("output") | Some("refresh") => {
                            self.error = Some(
                                "This action outcome is not supported by service mode.".into(),
                            );
                        }
                        _ => {
                            self.error =
                                Some("The service returned an unsupported action outcome.".into());
                        }
                    }
                    cx.notify();
                }
                Some("preview") if request == Some(self.state.generation) => {
                    let source = event
                        .get("source")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    let token = source.rsplit('/').next().unwrap_or_default();
                    let provider = event
                        .get("provider")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let id = event
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    if let Some(service) = &mut self.service {
                        service.record_preview_source(&provider, &id, token);
                    }
                    if let Some(pixels) = self
                        .service
                        .as_ref()
                        .and_then(|service| service.preview(token))
                    {
                        let key = PathBuf::from(source);
                        if let Some(image) =
                            crate::ui::preview_image::PreparedPreview::new(Preview::Pixels {
                                bgra: pixels.bgra,
                                width: pixels.width,
                                height: pixels.height,
                            })
                            .ok()
                            .and_then(|prepared| prepared.image)
                        {
                            self.cache_preview(key, image);
                        }
                        cx.notify();
                    }
                }
                Some("icon") if request == Some(self.state.generation) => {
                    let source = event
                        .get("source")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    let token = source.rsplit('/').next().unwrap_or_default();
                    let provider = event
                        .get("provider")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let id = event
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    if let Some(service) = &mut self.service {
                        service.record_icon_source(&provider, &id, token);
                    }
                    if let Some(pixels) = self
                        .service
                        .as_ref()
                        .and_then(|service| service.icon(token))
                    {
                        let key = PathBuf::from(source);
                        if let Some(image) =
                            crate::ui::preview_image::PreparedPreview::new(Preview::Pixels {
                                bgra: pixels.bgra,
                                width: pixels.width,
                                height: pixels.height,
                            })
                            .ok()
                            .and_then(|prepared| prepared.image)
                        {
                            self.cache_service_icon(key, image);
                        }
                        cx.notify();
                    }
                }
                _ => {}
            }
        }
        present
    }

    /// Keep the newest wallpaper thumbnails and drop the oldest source when the
    /// budget is reached. Sources are revision-scoped, so an evicted one is
    /// simply re-fetched if the strip scrolls back to it.
    fn cache_preview(&mut self, key: PathBuf, image: Arc<gpui::RenderImage>) {
        if !self.preview_cache.contains_key(&key) {
            while self.preview_cache.len() >= MAX_PREVIEW_CACHE {
                let Some(evicted) = self.preview_order.pop_front() else {
                    break;
                };
                self.preview_cache.remove(&evicted);
            }
            self.preview_order.push_back(key.clone());
        }
        self.preview_cache.insert(key, image);
    }

    fn preview_image(&self, item: &crate::core::Item) -> Option<Arc<gpui::RenderImage>> {
        let service = self.service.as_ref()?;
        let source = service
            .preview_sources
            .get(&(item.provider.0.clone(), item.id.0.clone()))?;
        self.preview_cache.get(&PathBuf::from(source)).cloned()
    }

    /// Move the strip by `delta` frames, wrapping at both ends. Returns false
    /// when the body is not a wallpaper strip, so the caller can fall through
    /// to ordinary list movement.
    fn step_filmstrip(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        if !self.is_filmstrip() || self.state.screen != Some(Screen::Search) {
            return false;
        }
        let count = self.state.items.len() as isize;
        if count == 0 {
            return true;
        }
        let current =
            selected_result_index(&self.state.items, &self.state.selection).unwrap_or(0) as isize;
        // A strip never ends: stepping past the last frame lands on the first
        // one and keeps rotating in the same direction.
        let next = (current + delta).rem_euclid(count) as usize;
        let item = self.state.items[next].clone();
        // Advance the running target by exactly one frame so the row keeps
        // travelling forward across the wrap instead of rewinding.
        self.filmstrip_target = self.filmstrip_target.round() + delta as f32;
        self.state.select_item(&item);
        self.refresh_actions();
        cx.notify();
        true
    }

    /// The strip owns the arrow keys while it is on screen; hand them back
    /// when the body is a list again.
    fn sync_filmstrip_keys(&mut self, cx: &mut Context<Self>) {
        let filmstrip = self.is_filmstrip();
        self.search_input.update(cx, |input, cx| {
            input.set_filmstrip(filmstrip, cx);
        });
    }

    /// Chase the selected index with the same exponential smoothing the
    /// reference strip uses. One value animates the whole row, so fast input
    /// stays bounded by a single chase instead of one animation per tile.
    fn advance_filmstrip(&mut self, cx: &mut Context<Self>) {
        if !self.is_filmstrip() {
            self.filmstrip_pos = 0.;
            self.filmstrip_target = 0.;
            return;
        }
        let Some(index) = selected_result_index(&self.state.items, &self.state.selection) else {
            return;
        };
        let count = self.state.items.len() as f32;
        let selected = index as f32;
        // The strip rotates forever, so a frame has many equivalent positions.
        // The running target is the authority while the strip itself is being
        // stepped; anything else that moves the selection (a click, a fresh
        // snapshot, the query changing) re-anchors to the nearest lap.
        if (self.filmstrip_target.rem_euclid(count) - selected).abs() > 0.5 {
            let mut target = (self.filmstrip_pos / count).round() * count + selected;
            if target - self.filmstrip_pos > count / 2. {
                target -= count;
            } else if target - self.filmstrip_pos < -count / 2. {
                target += count;
            }
            self.filmstrip_target = target;
        }
        let target = self.filmstrip_target;
        if crate::macos::reduce_motion() {
            if self.filmstrip_pos != target {
                self.filmstrip_pos = target;
                cx.notify();
            }
            return;
        }
        let delta = target - self.filmstrip_pos;
        if delta.abs() < 0.002 {
            if self.filmstrip_pos != target {
                self.filmstrip_pos = target;
                cx.notify();
            }
            return;
        }
        let k = 1. - (-(1. / 60.) / FILMSTRIP_CHASE).exp();
        self.filmstrip_pos += delta * k;
        cx.notify();
    }

    /// Which strip ladder this view uses. Palette cards are their own component:
    /// the same five-frame strip at a smaller size.
    fn strip_geometry(&self) -> &'static StripGeometry {
        if self.is_palette_strip() {
            &THEME_STRIP
        } else {
            &WALLPAPER_STRIP
        }
    }

    /// The strip: a focused frame with shrinking neighbours, clipped at both
    /// ends. Frames are absolutely placed so one animated value can move the
    /// whole row.
    fn filmstrip_body(&mut self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let geometry = self.strip_geometry();
        let width = geometry.width();
        let band = geometry.band();
        // The outer frames' outer edges are the window edges, so the strip is
        // exactly as wide as the window at full scale.
        let scale = (self.effective_width() / width).clamp(0.35, 1.);
        let pos = self.filmstrip_pos;
        let selected = selected_result_index(&self.state.items, &self.state.selection);
        let view = cx.entity().downgrade();
        let mut strip = div()
            .debug_selector(|| "filmstrip".into())
            .relative()
            .w_full()
            .h(px(band))
            .overflow_hidden();
        // The strip is endless: the frames drawn are the slots nearest the
        // animation position, and every slot wraps onto an item, so stepping
        // past either end keeps rotating in the same direction.
        let count = self.state.items.len() as f32;
        let anchor = pos.round();
        let half = FILMSTRIP_WINDOW as i32;
        let mut slots: Vec<(f32, usize)> = (-half..=half)
            .map(|step| {
                let slot = anchor + step as f32;
                (slot - pos, slot.rem_euclid(count) as usize)
            })
            .collect();
        // Nearest first, and never the same wallpaper twice: a short strip has
        // fewer frames to show than there are slots.
        slots.sort_by(|a, b| a.0.abs().total_cmp(&b.0.abs()));
        let mut drawn: Vec<usize> = Vec::new();
        slots.retain(|(_, index)| {
            if drawn.contains(index) {
                return false;
            }
            drawn.push(*index);
            true
        });
        // Nearer tiles paint over farther ones, as in the reference: sort by
        // distance so the focused card is always on top of its neighbours.
        let mut tiles: Vec<(f32, gpui::Div)> = Vec::new();
        for (offset, index) in slots {
            let item = &self.state.items[index];
            // Slots past the last distinct one keep its size, so the outer
            // frames never pop while the row glides between them.
            let distance = offset.abs().min(geometry.slot_w.len() as f32 - 1.);
            let tile_w = filmstrip_slot(&geometry.slot_w, distance) * scale;
            let tile_h = filmstrip_slot(&geometry.slot_h, distance) * scale;
            let centre = filmstrip_slot(&geometry.slot_cx, distance) * scale;
            let x = width / 2. + if offset < 0. { -centre } else { centre } - tile_w / 2.;
            // Centred in the band, which keeps 16 of air above and below.
            let y = STRIP_INSET + (geometry.frame_h - tile_h) / 2.;
            let bright = filmstrip_slot(&geometry.bright, distance);
            let focused = selected == Some(index);
            // Small radii keep the joins tight; the strip reads as one band.
            let radius = (if focused { 8. } else { 6. }) * scale;
            let card = self.service.as_ref().and_then(|service| {
                service
                    .theme_cards
                    .get(&(item.provider.0.clone(), item.id.0.clone()))
                    .cloned()
            });
            let mut tile = div()
                .debug_selector(move || format!("filmstrip-tile-{index}"))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(tile_w))
                .h(px(tile_h))
                .rounded(px(radius))
                .overflow_hidden()
                .bg(theme.divider);
            let focus_color = if let Some(card) = &card {
                // The card is the theme itself while focused and a quiet panel
                // at distance, so a light theme can never outshine the frame
                // being looked at. The palette stays legible at every size.
                tile = tile.bg(if focused {
                    card.background
                } else if crate::macos::increase_contrast() {
                    theme.background
                } else {
                    theme.panel()
                });
                let dots_top = filmstrip_slot(&THEME_DOTS_TOP, distance) * scale;
                let dot = filmstrip_slot(&THEME_DOTS, distance) * scale;
                let gap = filmstrip_slot(&THEME_DOT_GAP, distance) * scale;
                tile = tile.child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .right(px(0.))
                        .top(px(dots_top))
                        .flex()
                        .justify_center()
                        .gap(px(gap))
                        .children(
                            card.swatches
                                .iter()
                                .map(|color| div().size(px(dot)).rounded_full().bg(*color)),
                        ),
                );
                // The two frames at the edge are read as palettes, not names.
                if distance < 1.5 {
                    let bottom = filmstrip_slot(&THEME_NAME_BOTTOM, distance) * scale;
                    tile = tile.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .right(px(0.))
                            .bottom(px(bottom))
                            .px(px(filmstrip_slot(&THEME_NAME_PAD, distance) * scale))
                            .text_center()
                            .text_size(px(filmstrip_slot(&THEME_NAME, distance) * scale))
                            .text_color(if focused {
                                card.foreground
                            } else {
                                theme.muted
                            })
                            .truncate()
                            .child(item.title.clone()),
                    );
                }
                if card.applied {
                    // The theme the desktop is wearing, in its own accent.
                    tile = tile.child(
                        div()
                            .debug_selector(move || format!("filmstrip-live-{index}"))
                            .absolute()
                            .top(px(10. * scale))
                            .right(px(10. * scale))
                            .size(px(5. * scale))
                            .rounded_full()
                            .bg(card.accent),
                    );
                }
                card.accent
            } else {
                let image = self.preview_image(item);
                tile = match image {
                    Some(image) => tile.child(
                        gpui::img(image)
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    ),
                    None => tile.child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(theme.muted)
                            .text_size(px((13. * scale).max(8.)))
                            // A provider option frame carries its own glyph;
                            // a card-less theme frame falls back to its name.
                            .child(icon_text(item).unwrap_or_else(|| {
                                item.title.chars().next().unwrap_or('◧').to_string()
                            })),
                    ),
                };
                // Distance dims rather than desaturates: one overlay, no image
                // filter. Fading toward the surface keeps light themes light.
                tile = tile.child(div().absolute().inset_0().bg(gpui::Hsla {
                    a: 1. - bright,
                    ..theme.background
                }));
                theme.accent
            };
            tile = tile.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(radius))
                    .border_1()
                    .border_color(if focused { focus_color } else { theme.divider }),
            );
            let item_for_click = item.clone();
            let view = view.clone();
            tile = tile.on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    if this.state.searching {
                        return;
                    }
                    this.state.select_item(&item_for_click);
                    this.refresh_actions();
                    window.focus(&this.search_input.read(cx).focus_handle(cx));
                    cx.notify();
                });
            });
            tiles.push((distance, tile));
        }
        tiles.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, tile) in tiles {
            strip = strip.child(tile);
        }
        div()
            .debug_selector(|| "filmstrip-body".into())
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .child(strip)
    }

    fn cache_service_icon(&mut self, key: PathBuf, image: Arc<gpui::RenderImage>) {
        let is_new = !self.icon_cache.contains_key(&key);
        let count = self
            .icon_cache
            .keys()
            .filter(|path| path.to_string_lossy().starts_with("image://maccer-icons/"))
            .count();
        if is_new
            && count >= MAX_SERVICE_ICON_CACHE
            && let Some(evicted) = self
                .icon_cache
                .keys()
                .find(|path| path.to_string_lossy().starts_with("image://maccer-icons/"))
                .cloned()
        {
            self.icon_cache.remove(&evicted);
        }
        self.icon_cache.insert(key, image);
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.screen.is_some() {
            self.hide(cx);
        } else {
            self.show(window, cx);
        }
    }

    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Remember which application the user was in before the launcher takes
        // focus. Never replace a captured target while already shown.
        self.stop_rex_output();
        self.rex_prompt = None;
        self.rex_output = None;
        self.rex_status = None;
        self.prepare_web_host(window);
        self.capture_paste_target();
        self.state.screen = Some(Screen::Search);
        self.was_active = false;
        self.fixed_top_offset = None;
        self.clear_preview(cx);
        self.replace_query(String::new(), cx);
        let showing_cached_home = self.home_items.is_some();
        if let Some(items) = self.home_items.clone() {
            self.state.items = items;
            self.state.selection = Default::default();
            self.state.selection.reconcile(&self.state.items);
        } else {
            self.state.items.clear();
            self.state.selection.reconcile(&self.state.items);
        }
        // Place (or re-center for this popup) before ordering the window front
        // so it never appears at an intermediate position.
        self.resize_window(window);
        cx.activate(true);
        window.activate_window();
        window.focus(&self.search_input.read(cx).focus_handle(cx));
        self.start_home_search(cx);
        if showing_cached_home {
            // Keep the cached home list on screen while the replacement is in
            // flight; the result handler will apply it when it arrives.
            self.state.searching = false;
        }
        cx.notify();
    }

    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.stop_rex_output();
        self.rex_prompt = None;
        self.rex_output = None;
        self.hide_web_preview(cx);
        self.state.screen = None;
        self.fixed_top_offset = None;
        self.clear_preview(cx);
        // An in-flight icon load is left to finish and be cached; scheduling the
        // next one is gated on the launcher being visible again.
        self.drag_start = None;
        self.output = None;
        self.was_active = false;
        self.state.generation = self.state.generation.wrapping_add(1);
        if let Some(cancellation) = self.search_cancellation.take() {
            cancellation.cancel();
        }
        if let Some(service) = &mut self.service {
            let _ = service.cancel();
        }
        self.actions.clear();
        self.action_item = None;
        self.pending_input = None;
        self.invalidate_activation();
        if self.hide_window {
            cx.hide();
        }
        cx.notify();
    }

    fn stop_rex_output(&mut self) {
        self.rex_output_generation = self.rex_output_generation.wrapping_add(1);
        self.rex_output = None;
        self.rex_output_scroll.set_offset(Default::default());
    }

    fn open_rex_prompt(&mut self, item: &Item, cx: &mut Context<Self>) {
        let Some(handle) = self.options.rex.clone() else {
            return;
        };
        let Some(terminal) = rex_terminal_from_item(item) else {
            return;
        };
        let payload = &item.payload;
        let app = payload
            .get("app")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("agent")
            .to_owned();
        let place = payload
            .get("place")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let status = payload
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        handle.opened(&terminal.block_id);
        self.hide_web_preview(cx);
        self.clear_preview(cx);
        self.stop_rex_output();
        let generation = self.rex_output_generation;
        self.rex_prompt = Some(RexPrompt {
            terminal: terminal.clone(),
            app,
            place,
            status,
            selected: 0,
        });
        self.state.screen = Some(Screen::RexPrompt);
        self.state.query.clear();
        self.state.items.clear();
        self.state.searching = false;
        self.state.selection = Default::default();
        self.actions.clear();
        self.action_item = None;
        self.error = None;
        self.search_input
            .update(cx, |input, cx| input.set_text(String::new(), cx));
        let handle_loop = handle;
        let terminal_loop = terminal;
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            loop {
                let alive = this
                    .update(cx, |this, _| {
                        this.rex_output_generation == generation && this.rex_prompt.is_some()
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                let read_handle = handle_loop.clone();
                let read_terminal = terminal_loop.clone();
                let output = cx
                    .background_executor()
                    .spawn(async move { read_handle.read_output(&read_terminal) })
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.rex_output_generation != generation || this.rex_prompt.is_none() {
                            return false;
                        }
                        let shown =
                            output.unwrap_or_else(|| "This terminal can't be read".to_owned());
                        if this.rex_output.as_deref() != Some(shown.as_str()) {
                            this.rex_output = Some(shown);
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
            }
        })
        .detach();
    }

    fn back_from_rex_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rex_prompt.is_none() {
            return;
        }
        self.stop_rex_output();
        self.rex_prompt = None;
        self.rex_output = None;
        self.state.screen = Some(Screen::Search);
        let query = match &self.options.rex {
            Some(handle) if !handle.settings().in_root => {
                format!("{} ", crate::rex::COMMAND_PREFIX)
            }
            _ => String::new(),
        };
        self.replace_query(query, cx);
        self.start_search(cx);
        window.focus(&self.search_input.read(cx).focus_handle(cx));
        self.resize_window(window);
        cx.notify();
    }

    fn show_in_rex_terminal(&mut self, terminal: crate::rex::Terminal, cx: &mut Context<Self>) {
        if let Some(handle) = self.options.rex.clone() {
            handle.opened(&terminal.block_id);
            handle.show_async(terminal);
        }
        self.stop_rex_output();
        self.rex_prompt = None;
        self.rex_output = None;
        self.hide(cx);
    }

    fn show_rex_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.rex_prompt.clone() else {
            return;
        };
        self.show_in_rex_terminal(prompt.terminal, cx);
    }

    fn confirm_rex_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.rex_prompt.clone() else {
            return;
        };
        let text = self.search_input.read(cx).text().trim().to_owned();
        let rows = rex_prompt_rows(&prompt, &text);
        let index = prompt.selected.min(rows.len().saturating_sub(1));
        let Some(row) = rows.get(index) else {
            return;
        };
        match row.action {
            RexPromptAction::Send => {
                if let Some(handle) = self.options.rex.clone() {
                    handle.send_async(prompt.terminal.clone(), text);
                }
                self.back_from_rex_prompt(window, cx);
            }
            RexPromptAction::Show => self.show_in_rex_terminal(prompt.terminal, cx),
        }
    }

    fn activate_rex_prompt_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prompt) = self.rex_prompt.as_mut() {
            let count = rex_prompt_rows(prompt, &self.search_input.read(cx).text());
            if index < count.len() {
                prompt.selected = index;
            }
        }
        self.confirm_rex_prompt(window, cx);
    }

    fn open_in_app_item(&mut self, item: &Item, cx: &mut Context<Self>) {
        if let Some(terminal) = rex_terminal_from_item(item) {
            self.show_in_rex_terminal(terminal, cx);
        }
    }

    fn on_toggle_agents(&mut self, _: &ToggleAgents, _: &mut Window, cx: &mut Context<Self>) {
        // The shared service owns the root snapshot and its hidden state;
        // toggling a frontend-only handle would not change the rows it sends.
        if self.coordinator.is_none() {
            return;
        }
        let Some(handle) = self.options.rex.clone() else {
            return;
        };
        let hidden = handle.toggle_hidden();
        self.rex_status = Some(
            if hidden {
                "Agents hidden"
            } else {
                "Agents shown"
            }
            .into(),
        );
        if self.state.screen == Some(Screen::Search) {
            self.start_search(cx);
        }
        cx.notify();
    }

    fn scroll_rex_preview(&mut self, delta: f32, cx: &mut Context<Self>) {
        if self.state.screen != Some(Screen::RexPrompt) {
            return;
        }
        let mut offset = self.rex_output_scroll.offset();
        offset.y += px(delta);
        self.rex_output_scroll.set_offset(offset);
        cx.notify();
    }

    fn on_scroll_preview_up(
        &mut self,
        _: &ScrollPreviewUp,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_rex_preview(-BODY_H / 2., cx);
    }

    fn on_scroll_preview_down(
        &mut self,
        _: &ScrollPreviewDown,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_rex_preview(BODY_H / 2., cx);
    }

    fn on_open_in_app(&mut self, _: &OpenInApp, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.screen == Some(Screen::RexPrompt) {
            self.show_rex_prompt(cx);
            return;
        }
        if self.options.rex.is_some()
            && let Some(item) = self.state.selection.current(&self.state.items).cloned()
            && item.provider.0 == crate::rex::PROVIDER_ID
            && item.payload.get("kind").and_then(serde_json::Value::as_str) == Some("agent")
        {
            self.open_in_app_item(&item, cx);
            return;
        }
        // Non-agent rows keep maccer's previous Cmd-Return behavior: open the
        // actions overlay.
        self.on_actions(&OpenActions, window, cx);
    }

    fn on_close_agent(&mut self, _: &CloseAgent, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.screen == Some(Screen::RexPrompt) {
            if let Some(prompt) = self.rex_prompt.clone()
                && let Some(handle) = self.options.rex.clone()
            {
                handle.close_async(prompt.terminal);
            }
            self.back_from_rex_prompt(window, cx);
            return;
        }
        if self.state.screen == Some(Screen::Search)
            && self.options.rex.is_some()
            && let Some(item) = self.state.selection.current(&self.state.items).cloned()
            && item.provider.0 == crate::rex::PROVIDER_ID
            && item.payload.get("kind").and_then(serde_json::Value::as_str) == Some("agent")
            && let Some(terminal) = rex_terminal_from_item(&item)
        {
            if let Some(handle) = self.options.rex.clone() {
                handle.close_async(terminal);
            }
            self.start_search(cx);
            cx.notify();
        }
    }

    fn rex_prompt_panel(&self, height: f32, theme: &Theme) -> gpui::Stateful<gpui::Div> {
        let raw = self
            .rex_output
            .clone()
            .unwrap_or_else(|| "Reading the terminal…".to_owned());
        let colors = self
            .options
            .rex
            .as_ref()
            .map(|handle| handle.settings().colors)
            .unwrap_or(false);
        div()
            .id("rex-agent-output")
            .debug_selector(|| "rex-agent-output".into())
            .w(px(PREVIEW_WIDTH))
            .h(px(height))
            .flex_shrink_0()
            .border_l_1()
            .border_color(theme.divider)
            .px(px(12.))
            .py(px(10.))
            .overflow_y_scroll()
            .track_scroll(&self.rex_output_scroll)
            .font_family("Menlo")
            .text_size(px(11.5))
            .line_height(px(15.))
            .text_color(theme.foreground)
            .child(crate::ui::terminal_view::styled_terminal(
                &raw, colors, theme, 11.5, 15.,
            ))
    }

    fn replace_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.query_changed(query.clone(), cx);
        self.search_input
            .update(cx, |input, cx| input.set_text(query, cx));
    }

    fn query_changed(&mut self, query: String, cx: &mut Context<Self>) {
        self.hide_web_preview(cx);
        self.drag_start = None;
        self.output = None;
        self.state.replace_query(query);
        self.actions.clear();
        self.action_item = None;
        self.invalidate_activation();
    }

    /// Capture the AppKit views for the retained window. Unit tests use GPUI's
    /// test platform, which has no native handle.
    fn prepare_web_host(&mut self, window: &mut Window) {
        if self.web_host.is_some() || cfg!(test) {
            return;
        }
        match crate::macos::WebHost::from_window(window) {
            Ok(host) => self.web_host = Some(host),
            Err(error) => tracing::debug!(%error, "web preview is unavailable"),
        }
    }

    /// Create the native web view if it does not exist yet. The host is
    /// captured when the launcher window is shown, so a launcher that never
    /// shows cannot create one. Tests run against GPUI's test platform, which
    /// has no native handle, and keep the field empty.
    fn ensure_web_preview(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<&mut crate::macos::WebPreview> {
        if self.web_preview.is_none() {
            let host = self.web_host.as_ref()?;
            let (sender, receiver) = async_channel::unbounded();
            let started = std::time::Instant::now();
            let preview = match crate::macos::WebPreview::new(host, sender) {
                Ok(preview) => preview,
                Err(error) => {
                    tracing::debug!(%error, "web preview could not be created");
                    return None;
                }
            };
            tracing::debug!(
                stage = "web_preview_create",
                duration_ms = started.elapsed().as_secs_f64() * 1000.,
                "web preview created"
            );
            self.web_preview = Some(preview);
            cx.spawn(async move |this, cx| {
                while let Ok(event) = receiver.recv().await {
                    if matches!(event, crate::macos::WebPreviewEvent::Hidden) {
                        // The native key monitor hid the page before GPUI saw
                        // the key, so the release is scheduled from here.
                        let _ = this.update(cx, |this, cx| this.schedule_web_preview_release(cx));
                    }
                }
            })
            .detach();
        }
        self.web_preview.as_mut()
    }

    /// Pay WebKit's process start-up while the user is still reading results.
    /// Only a selected web result is worth it: a launcher search that will open
    /// an app or a file must not start WebKit. The first navigation is what
    /// spawns the WebContent process, so the warm load is an empty document
    /// rather than any search page.
    fn maybe_prewarm_web(&mut self, cx: &mut Context<Self>) {
        let selected = self.state.selection.current(&self.state.items);
        if !self.options.web.should_prewarm(selected) {
            return;
        }
        self.warm_web_preview(cx);
    }

    fn warm_web_preview(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.ensure_web_preview(cx) else {
            return;
        };
        let started = std::time::Instant::now();
        match preview.warm() {
            Ok(()) => tracing::debug!(
                stage = "web_preview_warm",
                duration_ms = started.elapsed().as_secs_f64() * 1000.,
                "web preview warmed"
            ),
            Err(error) => tracing::debug!(%error, "web preview could not be warmed"),
        }
    }

    /// Returns true when the page was placed in the launcher. A false result
    /// lets the caller fall back to the normal browser action.
    fn show_web_preview(&mut self, url: String, cx: &mut Context<Self>) -> bool {
        if !self.options.web.inline {
            return false;
        }
        // Showing the panel is an instant re-open, so a pending idle release
        // must not drop the document underneath it.
        self.web_preview_idle = None;
        let Some(preview) = self.ensure_web_preview(cx) else {
            return false;
        };
        match preview.show(&url) {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(%error, "web preview could not load the page");
                false
            }
        }
    }

    fn hide_web_preview(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.web_preview else {
            return;
        };
        if !preview.is_visible() {
            return;
        }
        preview.hide();
        self.schedule_web_preview_release(cx);
    }

    /// Release a hidden page's document once an immediate re-open is unlikely.
    /// The WebKit processes stay warm, so the next search still skips start-up.
    fn schedule_web_preview_release(&mut self, cx: &mut Context<Self>) {
        let idle_release = self.options.web.idle_release;
        if idle_release.is_zero() {
            return;
        }
        let Some(preview) = &self.web_preview else {
            return;
        };
        if preview.is_visible() {
            return;
        }
        let this = cx.entity().downgrade();
        self.web_preview_idle = Some(cx.spawn(async move |_, cx| {
            gpui::Timer::after(idle_release).await;
            let _ = this.update(cx, |this, _| {
                let Some(preview) = &mut this.web_preview else {
                    return;
                };
                if preview.is_visible() {
                    return;
                }
                preview.release_page();
                tracing::debug!(
                    stage = "web_preview_release",
                    "web preview document released"
                );
            });
        }));
    }

    fn clear_preview(&mut self, _cx: &mut Context<Self>) {
        if let Some(service) = &mut self.service {
            service.invalidate_details();
        }
        if let Some(token) = self.preview_cancellation.take() {
            token.cancel();
        }
        // Keep decoded pixels and uploaded textures for synchronous revisits.
        self.preview_image = None;
        self.preview_loading_visible = false;
        self.preview_key = None;
        self.preview = None;
        self.preview_started = None;
        self.preview_span = None;
        self.preview_applied_at = None;
        self.preview_scroll.set_offset(Default::default());
    }
    fn has_preview(&self) -> bool {
        self.preview_enabled
            && self.state.screen == Some(Screen::Search)
            && self.preview_key.is_some()
    }
    fn base_width(&self) -> f32 {
        self.options.width.clamp(WINDOW_W_MIN, WINDOW_W_MAX)
    }

    fn effective_width(&self) -> f32 {
        if self.is_filmstrip() {
            return self.strip_geometry().width();
        }
        let base = self.base_width();
        if self.has_preview() || self.state.screen == Some(Screen::RexPrompt) {
            base + PREVIEW_WIDTH
        } else {
            base
        }
    }

    /// Placeholder phrase for the current scope (§9).
    fn search_placeholder(&self) -> String {
        if self.state.screen == Some(Screen::RexPrompt)
            && let Some(prompt) = &self.rex_prompt
        {
            return format!("message {} in {}", prompt.app, prompt.place);
        }
        if self.is_filmstrip() {
            return if self.is_palette_strip() {
                "search themes".into()
            } else {
                "search walls".into()
            };
        }
        let query = self.state.query.trim_start();
        if query.starts_with(">") {
            return "run a command".into();
        }
        if query.starts_with('/') {
            if query.starts_with("/themes") {
                return "search themes".into();
            }
            if query.starts_with("/walls") {
                return "search walls".into();
            }
            if !query.starts_with("/apps") {
                return "search files".into();
            }
        }
        if query.starts_with(':') {
            return "search clipboard".into();
        }
        if query.trim_start().starts_with(crate::rex::COMMAND_PREFIX) {
            return "search agents".into();
        }
        if self
            .service
            .as_ref()
            .is_some_and(|service| service.provider_scope)
        {
            let provider = self
                .state
                .items
                .first()
                .map(|item| item.provider.0.as_str())
                .unwrap_or_default();
            return match provider {
                "files" => "search files".into(),
                "clipboard" => "search clipboard".into(),
                "themes" => "search themes".into(),
                "wallpapers" => "search walls".into(),
                "shell" => "run a command".into(),
                _ => "search apps".into(),
            };
        }
        "search apps".into()
    }

    /// A wallpaper browse is a wide strip, not a list, and never a detail view.
    fn is_filmstrip(&self) -> bool {
        self.service.as_ref().is_some_and(|service| {
            service.layout == crate::ui::service_backend::ServiceLayout::Filmstrip
        }) && self.state.screen == Some(Screen::Search)
            && !self.state.items.is_empty()
    }
    /// A strip whose frames are palette cards rather than wallpaper images.
    ///
    /// One card is enough to pick the ladder: the theme scope also publishes
    /// plain option frames (install, uninstall), and those must be drawn at the
    /// same scale as the palettes beside them rather than flipping the whole
    /// strip to the larger wallpaper geometry.
    fn is_palette_strip(&self) -> bool {
        self.is_filmstrip()
            && self
                .service
                .as_ref()
                .is_some_and(|service| !service.theme_cards.is_empty())
    }
    fn on_toggle_preview(&mut self, _: &TogglePreview, _: &mut Window, cx: &mut Context<Self>) {
        self.preview_enabled = !self.preview_enabled;
        self.clear_preview(cx);
        cx.notify();
    }
    fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        if self.service.is_some() {
            // Keep the prior result display stable while its replacement is
            // pending. ServiceBackend already revoked action/detail authority.
            if self.state.searching {
                return;
            }
            let selected = (self.preview_enabled
                && !self.state.searching
                && self.state.screen == Some(Screen::Search))
            .then(|| self.state.selection.current(&self.state.items).cloned())
            .flatten();
            let selected = selected.filter(|item| {
                // Application details repeat the row and force the window open
                // wider. The result row already carries the name and type.
                item.provider.0 != "apps"
                    && self.service.as_ref().is_some_and(|service| {
                        service.has_details
                            && service
                                .details_available
                                .get(&(item.provider.0.clone(), item.id.0.clone()))
                                .copied()
                                .unwrap_or(false)
                    })
            });
            let Some(item) = selected else {
                if self.preview_key.is_some() {
                    self.clear_preview(cx);
                }
                return;
            };
            let key = (
                item.provider.0.clone(),
                item.id.0.clone(),
                self.state.generation,
            );
            if self.preview_key.as_ref() == Some(&key) {
                return;
            }
            self.clear_preview(cx);
            self.preview_key = Some(key.clone());
            // Loading only appears after 150 ms, the same deadline as embedded
            // previews. A fast service detail never flashes the label.
            self.preview_loading_visible = false;
            let this = cx.entity().downgrade();
            let watch_key = key.clone();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.preview_key.as_ref() == Some(&watch_key)
                        && this.preview.is_none()
                        && this
                            .service
                            .as_ref()
                            .is_none_or(|service| service.preview.is_none())
                    {
                        this.preview_loading_visible = true;
                        cx.notify();
                    }
                });
            })
            .detach();
            if let Err(error) = self.service.as_mut().unwrap().details(
                self.state.generation,
                &item.provider.0,
                &item.id.0,
            ) {
                self.preview_loading_visible = false;
                self.preview = Some(Preview::Info(error));
            }
            return;
        }
        if self.state.searching {
            return;
        }
        let selected = if self.preview_enabled && self.state.screen == Some(Screen::Search) {
            self.state.selection.current(&self.state.items).cloned()
        } else {
            None
        };
        let selected = selected.and_then(|item| {
            self.coordinator
                .as_ref()?
                .registry
                .get(&item.provider)
                .filter(|p| p.supports_preview(&item))
                .map(|p| (item, p))
        });
        let Some((item, provider)) = selected else {
            if self.preview_key.is_some() {
                self.clear_preview(cx);
            }
            return;
        };
        let key = (
            item.provider.0.clone(),
            item.id.0.clone(),
            provider.preview_revision(&item),
        );
        if self.preview_key.as_ref() == Some(&key) {
            return;
        }
        self.clear_preview(cx);
        self.preview_key = Some(key.clone());
        static REQUEST_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let request_id = REQUEST_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let span = tracing::debug_span!("preview", request_id, provider = %key.0, revision = key.2);
        self.preview_span = Some(span.clone());
        let cache_started = std::time::Instant::now();
        if let Some(image) = self.preview_images.get(&key) {
            self.preview_image = Some(image);
            self.preview = Some(Preview::Image { png: vec![] });
            span.in_scope(|| {
                tracing::debug!(
                    stage = "decoded_cache_lookup",
                    cache_hit = true,
                    duration_ms = cache_started.elapsed().as_secs_f64() * 1000.,
                    "preview stage"
                )
            });
            return;
        }
        span.in_scope(|| {
            tracing::debug!(
                stage = "decoded_cache_lookup",
                cache_hit = false,
                duration_ms = cache_started.elapsed().as_secs_f64() * 1000.,
                "preview stage"
            )
        });
        let token = CancellationToken::default();
        self.preview_cancellation = Some(token.clone());
        let started = std::time::Instant::now();
        self.preview_started = Some(started);
        span.in_scope(|| tracing::debug!("preview requested"));
        self.watch_preview_deadline(key.clone(), token.clone(), cx);
        self.watch_preview_loading(key.clone(), token.clone(), cx);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if token.is_cancelled() {
                return;
            }
            let worker_token = token.clone();
            let worker_span = span.clone();
            let (result, completed_at) = cx
                .background_executor()
                .spawn(async move {
                    worker_span.in_scope(|| {
                        tracing::debug!(
                            stage = "worker_queue_wait",
                            duration_ms = started.elapsed().as_secs_f64() * 1000.,
                            "preview stage"
                        );
                        let provider_started = std::time::Instant::now();
                        let preview = provider.preview(&item, &worker_token);
                        tracing::debug!(
                            stage = "provider_preview",
                            duration_ms = provider_started.elapsed().as_secs_f64() * 1000.,
                            success = preview.is_ok(),
                            "preview stage"
                        );
                        let result = preview.and_then(|preview| {
                            preview
                                .map(crate::ui::preview_image::PreparedPreview::new)
                                .transpose()
                        });
                        tracing::debug!(
                            elapsed_ms = started.elapsed().as_secs_f64() * 1000.,
                            success = result.is_ok(),
                            "preview worker completed"
                        );
                        (result, std::time::Instant::now())
                    })
                })
                .await;
            if token.is_cancelled() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                span.in_scope(|| {
                    tracing::debug!(
                        stage = "ui_dispatch_wait",
                        duration_ms = completed_at.elapsed().as_secs_f64() * 1000.,
                        "preview stage"
                    );
                    this.apply_prepared_preview(&key, result, cx);
                });
            });
        })
        .detach();
    }
    fn watch_preview_loading(
        &self,
        key: crate::ui::preview_image::PreviewKey,
        token: CancellationToken,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            let _ = this.update(cx, |this, cx| {
                if !token.is_cancelled()
                    && this.preview_key.as_ref() == Some(&key)
                    && this.preview.is_none()
                {
                    this.preview_loading_visible = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn watch_preview_deadline(
        &self,
        key: (String, String, u64),
        token: CancellationToken,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(2))
                .await;
            let _ = this.update(cx, |this, cx| {
                if token.is_cancelled()
                    || this.preview_key.as_ref() != Some(&key)
                    || this.preview.is_some()
                {
                    return;
                }
                // Explain the delay without cancelling valid slow work (PDFs
                // retain their backend deadline). A late result may still display
                // and populate the cache; selection changes still cancel it.
                tracing::warn!(provider = %key.0, "preview loading is slow");
                this.apply_preview(
                    &key,
                    Ok(Some(Preview::Info(
                        "Preview is taking too long. Use Quick Look.".into(),
                    ))),
                    cx,
                );
            });
        })
        .detach();
    }

    fn apply_preview(
        &mut self,
        key: &(String, String, u64),
        result: Result<Option<Preview>>,
        cx: &mut Context<Self>,
    ) {
        let prepared = result.and_then(|preview| {
            preview
                .map(crate::ui::preview_image::PreparedPreview::new)
                .transpose()
        });
        self.apply_prepared_preview(key, prepared, cx);
    }

    fn apply_prepared_preview(
        &mut self,
        key: &crate::ui::preview_image::PreviewKey,
        result: Result<Option<crate::ui::preview_image::PreparedPreview>>,
        cx: &mut Context<Self>,
    ) {
        if self.preview_key.as_ref() != Some(key) {
            return;
        }
        let applied_at = std::time::Instant::now();
        let span = self
            .preview_span
            .clone()
            .unwrap_or_else(tracing::Span::none);
        let _entered = span.enter();
        self.preview = match result {
            Ok(Some(prepared)) => {
                if let Some(image) = prepared.image {
                    self.preview_images.insert(key.clone(), image.clone());
                    self.preview_image = Some(image);
                }
                Some(prepared.preview)
            }
            Ok(None) => Some(Preview::Info("No preview available".into())),
            Err(error) => Some(Preview::Info(format!("Preview unavailable: {error}"))),
        };
        self.preview_applied_at = Some(std::time::Instant::now());
        tracing::debug!(
            stage = "ui_apply",
            duration_ms = applied_at.elapsed().as_secs_f64() * 1000.,
            elapsed_ms = self
                .preview_started
                .map(|start| start.elapsed().as_secs_f64() * 1000.),
            "preview stage"
        );
        cx.notify();
    }
    fn preview_panel(&self, height: f32) -> gpui::Stateful<gpui::Div> {
        let mut panel = div()
            .id("file-preview")
            .debug_selector(|| "file-preview".into())
            .w(px(PREVIEW_WIDTH))
            .h(px(height))
            .flex_shrink_0()
            .border_l_1()
            .border_color(self.theme.divider)
            .px(px(16.))
            .py(px(12.))
            .overflow_y_scroll()
            .track_scroll(&self.preview_scroll)
            .font_family("Menlo")
            .text_size(px(13.))
            .line_height(px(17.))
            .text_color(self.theme.foreground);
        if let Some(preview) = self
            .service
            .as_ref()
            .and_then(|service| service.preview.as_ref())
        {
            if preview.blocks.is_empty() {
                return panel
                    .text_color(self.theme.muted)
                    .child("Preview unavailable");
            }
            return panel.children(preview.elements(
                &self.icon_cache,
                &self.preview_cache,
                &self.theme,
            ));
        }
        match &self.preview {
            Some(Preview::Text { text, truncated }) => {
                panel = panel.child(div().font_family("Menlo").child(text.clone()));
                if *truncated {
                    panel = panel.child(
                        div()
                            .pt(px(8.))
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .text_color(self.theme.muted)
                            .child("First 64 KiB shown. Use Quick Look for the full file."),
                    );
                }
            }
            Some(Preview::Image { .. } | Preview::Pixels { .. }) => {
                if let Some(image) = &self.preview_image {
                    panel = panel.child(
                        gpui::img(image.clone())
                            .object_fit(gpui::ObjectFit::Contain)
                            .max_w_full()
                            .max_h(px(height - 24.)),
                    );
                }
            }
            Some(Preview::Info(message)) => {
                panel = panel.text_color(self.theme.muted).child(message.clone());
            }
            None if self.preview_loading_visible => {
                panel = panel.text_color(self.theme.muted).child("Loading preview…");
            }
            None => {
                panel = panel
                    .text_color(self.theme.muted)
                    .child("Preview unavailable");
            }
        }
        panel
    }
    fn on_drag_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.dragging()
            || self.state.screen != Some(Screen::Search)
            || self.activation_in_flight.is_some()
            || self.state.searching
        {
            self.drag_start = None;
            return;
        }
        let Some((_, start)) = &self.drag_start else {
            return;
        };
        if (event.position.x - start.x).abs() + (event.position.y - start.y).abs() < px(8.) {
            return;
        }
        let (item, _) = self.drag_start.take().unwrap();
        if let Some(provider) = self
            .coordinator
            .as_ref()
            .and_then(|c| c.registry.get(&item.provider))
            && provider.supports_drag(&item)
            && let Err(error) = provider.begin_drag(&item)
        {
            self.error = Some(format!("Could not drag file: {error}"));
            cx.notify();
        }
    }
    fn invalidate_activation(&mut self) {
        if let Some(cancellation) = self.activation_cancellation.take() {
            cancellation.cancel();
        }
        // A pending paste belongs to the activation that started it. Cancel it
        // on query changes, dismissal, or a newer activation.
        self.cancel_paste();
        self.activation_serial = self.activation_serial.wrapping_add(1);
        self.activation_in_flight = None;
    }

    /// Capture the frontmost application's pid as the paste target. Called when
    /// the launcher is shown, before it activates and steals focus. Our own pid
    /// and invalid pids are rejected so the launcher never pastes into itself.
    fn capture_paste_target(&mut self) {
        if self.service.is_some() || self.state.screen.is_some() {
            return;
        }
        let Some(backend) = self.paste_backend.as_ref() else {
            return;
        };
        // Ignore our own pid and empty readings so the last external application
        // is retained rather than clobbered by the launcher itself.
        if let Some(pid) =
            (backend.frontmost)().filter(|pid| *pid > 0 && *pid != std::process::id() as i32)
        {
            self.paste_target = Some(pid);
        }
    }

    fn visible_error(&self) -> Option<&String> {
        // A query or paste error wins; otherwise surface a stale/missing palette.
        self.error
            .as_ref()
            .or(self.paste_error.as_ref())
            .or(self.presentation_error.as_ref())
            .or(self.theme_error.as_ref())
    }

    fn cancel_paste(&mut self) {
        if let Some(token) = self.paste_cancellation.take() {
            token.cancel();
        }
    }

    /// Copy `text` to the pasteboard, return to the saved application, and send
    /// Command-V after a short delay so activation can finish. Failures before
    /// hiding keep the launcher open with a visible error. A failure after
    /// hiding is remembered for the next time the launcher opens rather than
    /// stealing focus. The keystroke re-checks the target, so it never pastes
    /// into the wrong application.
    fn paste_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.paste_error = None;
        let Some(pid) = self.paste_target else {
            self.error = Some(
                "Nothing to paste into. Open the launcher while another app is frontmost.".into(),
            );
            cx.notify();
            return;
        };
        let Some(backend) = self.paste_backend.as_ref() else {
            self.error = Some("Paste is unavailable in service mode.".into());
            return;
        };
        let prepare = backend.prepare.clone();
        let send = backend.send.clone();
        if let Err(error) = prepare(&text, pid) {
            self.error = Some(format!("Could not paste: {error}"));
            cx.notify();
            return;
        }
        // The target now owns the clipboard text; hide and let it activate.
        self.hide(cx);
        self.cancel_paste();
        let token = CancellationToken::default();
        self.paste_cancellation = Some(token.clone());
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(PASTE_DELAY_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                if token.is_cancelled() {
                    return;
                }
                this.paste_cancellation = None;
                if let Err(error) = send(pid) {
                    this.paste_error = Some(format!("Could not paste: {error}. The text is still on the clipboard for manual pasting."));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn apply_action_outcome(&mut self, outcome: ActionOutcome, cx: &mut Context<Self>) {
        match outcome {
            ActionOutcome::Close => self.hide(cx),
            ActionOutcome::KeepOpen(message) => {
                self.error = Some(message);
                cx.notify();
            }
            ActionOutcome::Output { title, text } => {
                self.output = Some((title, text));
                self.output_scroll.set_offset(Default::default());
                self.state.screen = Some(Screen::Output);
                self.error = None;
                cx.notify();
            }
            ActionOutcome::SetQuery(query) => {
                self.replace_query(query, cx);
                self.start_search(cx);
            }
            ActionOutcome::RefreshSearch => {
                self.state.screen = Some(Screen::Search);
                self.output = None;
                self.action_item = None;
                self.error = None;
                self.clear_preview(cx);
                self.refresh_actions();
                self.start_search(cx);
                cx.notify();
            }
            ActionOutcome::PasteText(text) => self.paste_text(text, cx),
        }
    }

    fn start_search(&mut self, cx: &mut Context<Self>) {
        self.start_search_with(cx, false);
    }

    /// Refresh the home view without depending on the route left by the last
    /// provider scope. Callers that already display cached home rows use this
    /// so the replacement cannot re-query an empty provider view.
    fn start_home_search(&mut self, cx: &mut Context<Self>) {
        self.start_search_with(cx, true);
    }

    fn start_search_with(&mut self, cx: &mut Context<Self>, home: bool) {
        if self.service.is_some() {
            // The service icon cache is already bounded. Query changes must not
            // evict the images still used by the displayed previous snapshot.
            self.actions.clear();
            self.action_item = None;
            self.state.searching = true;
        }
        if let Some(service) = &mut self.service {
            let (request, result) = if home {
                service.search_home()
            } else {
                service.search(self.state.query.clone())
            };
            self.state.generation = request;
            self.error = result.err();
            self.state.searching = self.error.is_none();
            return;
        }
        let Some(coordinator) = &self.coordinator else {
            return;
        };
        if let Some(cancellation) = self.search_cancellation.take() {
            cancellation.cancel();
        }
        let session = coordinator.start(self.state.query.clone());
        self.search_cancellation = Some(session.cancellation.clone());
        let generation = session.generation;
        self.state.generation = generation;
        let receiver = session.receiver;
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Ok(update) = receiver.recv().await {
                let generation = update.generation;
                let mut items = update.items;
                let errors = update.errors;
                let complete = update.complete;
                let result = this.update(cx, |this, cx| {
                    items.truncate(result_limit(this.options.max_results));
                    if this.state.apply_search_update(generation, items, complete) {
                        if complete && this.state.query.is_empty() {
                            this.home_items = Some(this.state.items.clone());
                        }
                        this.error = errors.first().map(|failure| failure.message.clone());
                        if this.state.screen != Some(Screen::Actions) {
                            this.refresh_actions();
                        }
                        this.schedule_icon_loads(cx);
                        this.keep_selection_visible();
                        this.maybe_prewarm_web(cx);
                        cx.notify();
                    }
                });
                if result.is_err() || complete {
                    break;
                }
            }
        })
        .detach();
    }

    /// Fill a bounded set of worker slots, selecting from the current viewport
    /// before warming offscreen results. No queued stale list survives a query
    /// change. Hidden/action/output screens stop new work but retain completions.
    fn schedule_icon_loads(&mut self, cx: &mut Context<Self>) {
        if self.state.screen != Some(Screen::Search) {
            return;
        }
        while let Some(path) = self.next_icon_to_load() {
            self.icon_loading.insert(path.clone());
            let this = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let load_path = path.clone();
                let image = cx
                    .background_executor()
                    .spawn(async move {
                        let started = std::time::Instant::now();
                        let image =
                            crate::macos::application_icon_pixels(&load_path).and_then(|pixels| {
                                crate::ui::preview_image::PreparedPreview::new(Preview::Pixels {
                                    bgra: pixels.bgra,
                                    width: pixels.width,
                                    height: pixels.height,
                                })
                                .ok()?
                                .image
                            });
                        tracing::debug!(
                            pipeline = "application_icon_pixels",
                            duration_ms = started.elapsed().as_secs_f64() * 1000.,
                            success = image.is_some(),
                            encoded_decode_required = false,
                            "application icon prepared"
                        );
                        image
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.icon_loading.remove(&path);
                    match image {
                        Some(image) => {
                            this.icon_cache.insert(path, image);
                        }
                        None => {
                            this.icon_failed.insert(path);
                        }
                    }
                    cx.notify();
                    this.schedule_icon_loads(cx);
                });
            })
            .detach();
        }
    }

    fn next_icon_to_load(&self) -> Option<PathBuf> {
        if self.icon_loading.len() >= MAX_ICON_LOADS {
            return None;
        }
        let items = &self.state.items;
        let viewport = self
            .icon_viewport
            .as_ref()
            .filter(|(generation, _)| *generation == self.state.generation)
            .map(|(_, range)| range.clone())
            .unwrap_or(0..visible_result_count(items.len()));
        let start = viewport.start.min(items.len());
        let end = viewport.end.min(items.len()).max(start);
        items[start..end]
            .iter()
            .chain(&items[..start])
            .chain(&items[end..])
            .find_map(|item| {
                let Some(crate::core::IconDescriptor::ApplicationBundle(path)) = &item.icon else {
                    return None;
                };
                if self.icon_cache.contains_key(path)
                    || self.icon_failed.contains(path)
                    || self.icon_loading.contains(path)
                {
                    return None;
                }
                Some(path.clone())
            })
    }

    /// The action panel: the selected row's own actions first, then whatever the
    /// provider published for the whole scope. Every entry carries its subject.
    fn refresh_actions(&mut self) {
        let mut actions: Vec<LauncherAction> = Vec::new();
        if let Some(item) = self.state.selection.current(&self.state.items).cloned() {
            if item.provider.0 == "picker" {
                actions.push(LauncherAction {
                    item,
                    action: Action {
                        id: ActionId("select-provider".into()),
                        title: "Select Provider".into(),
                    },
                });
            } else {
                actions.extend(
                    self.item_actions(&item)
                        .into_iter()
                        .map(|action| LauncherAction {
                            item: item.clone(),
                            action,
                        }),
                );
            }
        }
        if let Some(service) = &self.service {
            actions.extend(
                service
                    .scope_actions()
                    .iter()
                    .cloned()
                    .map(|entry| LauncherAction {
                        item: entry.item,
                        action: entry.action,
                    }),
            );
        }
        self.actions = actions;
        if self.state.screen == Some(Screen::Actions) && !self.actions_query.is_empty() {
            let visible = self.visible_action_indices();
            if !visible.contains(&self.state.action_index) {
                self.state.action_index = visible.first().copied().unwrap_or(0);
            }
        } else {
            self.state.action_index = self
                .state
                .action_index
                .min(self.actions.len().saturating_sub(1));
        }
    }

    /// The actions the row itself publishes, in provider order. The first one is
    /// what Return runs, and the capability a frontend attaches to a row (the
    /// native web panel) keys off that action rather than a provider id.
    fn item_actions(&self, item: &Item) -> Vec<Action> {
        self.service
            .as_ref()
            .and_then(|service| {
                service
                    .authorized_actions
                    .get(&(item.provider.0.clone(), item.id.0.clone()))
                    .cloned()
            })
            .or_else(|| {
                self.coordinator.as_ref().and_then(|coordinator| {
                    coordinator
                        .registry
                        .get(&item.provider)
                        .map(|p| p.actions(item))
                })
            })
            .unwrap_or_default()
    }

    /// The panel labels `state` shows: the action titles, in panel order.
    fn action_titles(&self) -> Vec<Action> {
        self.actions
            .iter()
            .map(|entry| entry.action.clone())
            .collect()
    }

    /// Indices into `self.actions` that match the overlay's filter query, in
    /// provider order. Uses the same nucleo fuzzy matcher as search.
    fn visible_action_indices(&self) -> Vec<usize> {
        filter_action_indices(&self.actions, &self.actions_query)
    }

    fn close_actions_overlay(&mut self, cx: &mut Context<Self>) {
        if self.state.screen == Some(Screen::Actions) {
            self.state.screen = Some(Screen::Search);
        }
        self.actions_query.clear();
        self.actions_input
            .update(cx, |input, cx| input.set_text(String::new(), cx));
        self.state.action_index = 0;
    }

    /// The actions of the selected row itself, ignoring scope commands. Tab and
    /// Return work on those, so a provider command can never take over the
    /// keyboard shortcut that runs the selection.
    fn selected_actions(&self) -> Vec<LauncherAction> {
        let Some(item) = self.state.selection.current(&self.state.items) else {
            return Vec::new();
        };
        self.actions
            .iter()
            .filter(|entry| entry.item.provider == item.provider && entry.item.id == item.id)
            .cloned()
            .collect()
    }

    fn keep_selection_visible(&self) {
        if self.state.screen == Some(Screen::Search)
            && let Some(index) = selected_result_index(&self.state.items, &self.state.selection)
        {
            self.list_scroll
                .scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn desired_size(&self) -> (f32, f32) {
        if self
            .web_preview
            .as_ref()
            .is_some_and(|preview| preview.is_visible())
        {
            return (self.effective_width(), WEB_PREVIEW_HEIGHT);
        }
        if self.is_filmstrip() {
            return (
                self.strip_geometry().width(),
                self.strip_geometry().window_height(),
            );
        }
        (self.effective_width(), WINDOW_H)
    }

    fn resize_window(&mut self, window: &mut Window) {
        let (width, height) = self.desired_size();
        let display = window
            .pointer_display()
            .map(|display| display.bounds())
            .unwrap_or_else(|| {
                Bounds::new(
                    point(gpui::px(0.), gpui::px(0.)),
                    size(gpui::px(1920.), gpui::px(1080.)),
                )
            });
        let desired = if let Some(top_offset) = self.fixed_top_offset {
            bounds_at_top(display, width, height, top_offset)
        } else {
            let bounds = centered_bounds(display, width, height);
            self.fixed_top_offset = Some(f32::from(bounds.origin.y) - f32::from(display.origin.y));
            bounds
        };
        let current = window.bounds();
        if ((current.origin.x - desired.origin.x).abs() > px(0.5)
            || (current.origin.y - desired.origin.y).abs() > px(0.5)
            || (current.size.width - desired.size.width).abs() > px(0.5)
            || (current.size.height - desired.size.height).abs() > px(0.5))
            && window.set_bounds(desired).is_err()
        {
            let desired_size = desired.size;
            if (current.size.width - desired_size.width).abs() > px(0.5)
                || (current.size.height - desired_size.height).abs() > px(0.5)
            {
                window.resize(desired_size);
            }
        }
        if self
            .web_preview
            .as_ref()
            .is_some_and(|preview| preview.is_visible())
            && let Some(preview) = &self.web_preview
        {
            preview.update_frame();
        }
    }

    fn move_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.screen == Some(Screen::RexPrompt) {
            let text = self.search_input.read(cx).text();
            if let Some(prompt) = self.rex_prompt.as_mut() {
                let count = rex_prompt_rows(prompt, &text).len().max(1);
                prompt.selected =
                    (prompt.selected as isize + delta).rem_euclid(count as isize) as usize;
            }
            cx.notify();
            return;
        }
        // A provider dialog is modal while it is open: arrows move its choice
        // list, never the results underneath it.
        if self.move_input(delta, cx) {
            return;
        }
        // A staged confirmation is modal: selection cannot move out from under
        // the consent the user is being asked for.
        if self
            .service
            .as_ref()
            .is_some_and(|service| service.pending_confirmation.is_some())
        {
            return;
        }
        if self.state.searching && self.state.screen == Some(Screen::Search) {
            return;
        }
        if self.state.screen == Some(Screen::Output) {
            let mut offset = self.output_scroll.offset();
            offset.y -= px(delta as f32 * 48.0);
            self.output_scroll.set_offset(offset);
            cx.notify();
            return;
        }
        if self.step_filmstrip(delta, cx) {
            return;
        }
        if self.state.screen == Some(Screen::Actions) {
            let visible = self.visible_action_indices();
            if !visible.is_empty() {
                let current = visible
                    .iter()
                    .position(|index| *index == self.state.action_index)
                    .unwrap_or(0) as isize;
                let next = (current + delta).rem_euclid(visible.len() as isize) as usize;
                // Map the filtered position back to the original action index so
                // activation always uses the same authority path.
                if let Some(original) = visible.get(next) {
                    self.state.action_index = *original;
                }
            }
        } else {
            self.state.move_selection(delta);
            self.refresh_actions();
            self.keep_selection_visible();
            self.maybe_prewarm_web(cx);
        }
        self.resize_window(window);
        cx.notify();
    }

    fn on_move_up(&mut self, _: &MoveUp, window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(-1, window, cx);
    }
    /// One wheel notch steps one wallpaper. Trackpad pixel deltas and wheel
    /// lines both accumulate here so a flick never skips several tiles.
    fn on_scroll_wheel(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_filmstrip() {
            return;
        }
        let (x, y) = match event.delta {
            gpui::ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
            gpui::ScrollDelta::Lines(delta) => (delta.x * 18., delta.y * 18.),
        };
        // A horizontal gesture wins when it is the larger one: the strip is a
        // horizontal surface, but many mice only send vertical notches.
        let step = if x.abs() > y.abs() { x } else { y };
        self.filmstrip_wheel += step;
        let notches = -(self.filmstrip_wheel / 24.).trunc();
        if notches != 0. {
            self.filmstrip_wheel += notches * 24.;
            self.move_selection(notches as isize, window, cx);
        }
    }

    fn on_move_down(&mut self, _: &MoveDown, window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(1, window, cx);
    }

    fn on_copy_output(&mut self, _: &CopyOutput, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, text)) = &self.output {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
        }
    }

    fn on_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.screen == Some(Screen::RexPrompt) {
            self.back_from_rex_prompt(window, cx);
            return;
        }
        // The actions overlay closes before leaving the search screen.
        if self.state.screen == Some(Screen::Actions) && self.pending_input.is_none() {
            self.close_actions_overlay(cx);
            self.error = None;
            window.focus(&self.search_input.read(cx).focus_handle(cx));
            cx.notify();
            return;
        }
        // The native key monitor normally hides the page first. This covers
        // Escape reaching GPUI after a click moved focus back to the input.
        if self
            .web_preview
            .as_ref()
            .is_some_and(|preview| preview.is_visible())
        {
            self.hide_web_preview(cx);
            window.focus(&self.search_input.read(cx).focus_handle(cx));
            self.resize_window(window);
            cx.notify();
            return;
        }
        // A provider dialog closes before anything else on screen.
        if self.cancel_input(cx) {
            window.focus(&self.search_input.read(cx).focus_handle(cx));
            self.resize_window(window);
            return;
        }
        // Escape dismisses a staged confirmation without sending an operation.
        if let Some(service) = &mut self.service
            && service.pending_confirmation.is_some()
        {
            service.cancel_confirmation();
            self.error = None;
            cx.notify();
            return;
        }
        if self.state.screen == Some(Screen::Search)
            && self
                .service
                .as_ref()
                .is_some_and(|service| service.provider_scope && self.state.query.is_empty())
        {
            if let Some(service) = &mut self.service {
                let (request, result) = service.home();
                self.state.generation = request;
                self.state.searching = result.is_ok();
                self.state.items.clear();
                self.state.screen = Some(Screen::Search);
                self.output = None;
                self.activation_in_flight = None;
                self.actions.clear();
                self.action_item = None;
                self.error = result.err();
            }
            self.resize_window(window);
            cx.notify();
            return;
        }
        if self.activation_in_flight.is_some() {
            let service_action = self.service.is_some();
            self.invalidate_activation();
            self.error = Some(if service_action {
                "Action continues in the background; its result will not change this view.".into()
            } else {
                "Action cancelled.".into()
            });
            cx.notify();
            return;
        }
        match self.state.escape() {
            EscapeResult::Back => {
                self.output = None;
                window.focus(&self.search_input.read(cx).focus_handle(cx));
                self.action_item = None;
                self.refresh_actions();
            }
            EscapeResult::Cleared => {
                self.replace_query(String::new(), cx);
                self.start_search(cx);
            }
            EscapeResult::Hide => self.hide(cx),
        }
        self.resize_window(window);
        cx.notify();
    }

    fn on_actions(&mut self, _: &OpenActions, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_input.is_some()
            || self.state.screen == Some(Screen::Output)
            || self.state.screen == Some(Screen::RexPrompt)
            || self.state.searching
        {
            return;
        }
        if self
            .service
            .as_ref()
            .is_some_and(|service| service.pending_confirmation.is_some())
        {
            return;
        }
        if self.state.screen == Some(Screen::Actions) {
            self.close_actions_overlay(cx);
            window.focus(&self.search_input.read(cx).focus_handle(cx));
            cx.notify();
            return;
        }
        self.refresh_actions();
        self.action_item = self.state.selection.current(&self.state.items).cloned();
        self.actions_query.clear();
        self.actions_input
            .update(cx, |input, cx| input.set_text(String::new(), cx));
        self.state.enter_actions(&self.action_titles());
        window.focus(&self.actions_input.read(cx).focus_handle(cx));
        cx.notify();
    }

    fn on_next_action(&mut self, _: &NextAction, _: &mut Window, cx: &mut Context<Self>) {
        if self.pending_input.is_some()
            || self.state.screen == Some(Screen::Output)
            || self.state.searching
        {
            return;
        }
        if self
            .service
            .as_ref()
            .is_some_and(|service| service.pending_confirmation.is_some())
        {
            return;
        }
        if self.state.screen == Some(Screen::Actions) {
            let visible = self.visible_action_indices();
            if !visible.is_empty() {
                let current = visible
                    .iter()
                    .position(|index| *index == self.state.action_index)
                    .unwrap_or(0);
                let next = (current + 1) % visible.len();
                self.state.action_index = visible[next];
                cx.notify();
            }
            return;
        }
        let Some(item) = self.state.selection.current(&self.state.items).cloned() else {
            return;
        };
        if item.provider.0 == "picker" {
            self.select_provider(&item, cx);
            return;
        }
        self.refresh_actions();
        if let Some(entry) = self.selected_actions().get(1).cloned() {
            self.activate(entry.item, entry.action, cx);
        }
    }

    fn select_provider(&mut self, item: &Item, cx: &mut Context<Self>) {
        if item.provider.0 == "picker"
            && let Some(prefix) = item.payload.get("prefix").and_then(|value| value.as_str())
        {
            self.replace_query(prefix.to_string(), cx);
            self.start_search(cx);
        }
    }

    fn on_provider_picker(&mut self, _: &ProviderPicker, _: &mut Window, cx: &mut Context<Self>) {
        if self.pending_input.is_some() {
            return;
        }
        if let Some(service) = &mut self.service {
            let (request, result) = service.home();
            self.state.generation = request;
            self.activation_in_flight = None;
            self.state.screen = Some(Screen::Search);
            self.output = None;
            self.state.query.clear();
            self.state.items.clear();
            self.state.searching = result.is_ok();
            self.actions.clear();
            self.action_item = None;
            self.error = result.err();
            self.search_input
                .update(cx, |input, cx| input.set_text(String::new(), cx));
            cx.notify();
            return;
        }
        self.replace_query(";".into(), cx);
        self.start_search(cx);
    }

    fn on_confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.screen == Some(Screen::RexPrompt) {
            self.confirm_rex_prompt(window, cx);
            return;
        }
        // A provider dialog is the innermost thing on screen: Return submits it.
        if self.pending_input.is_some() {
            self.submit_input(cx);
            return;
        }
        // A staged confirmation takes priority over every other Return target.
        if let Some(service) = &mut self.service
            && service.pending_confirmation.is_some()
        {
            let staged = service.pending_confirmation.as_ref().map(|staged| {
                (
                    staged.provider.clone(),
                    staged.id.clone(),
                    staged.action.id.0.clone(),
                )
            });
            match service.confirm() {
                Ok(request) => {
                    self.activation_in_flight = Some(request);
                    self.activation_anchor = staged;
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
            cx.notify();
            return;
        }
        if self.state.screen == Some(Screen::Output) || self.state.searching {
            return;
        }
        if self.state.screen == Some(Screen::Actions) {
            let visible = self.visible_action_indices();
            let entry = visible
                .iter()
                .position(|index| *index == self.state.action_index)
                .and_then(|position| visible.get(position))
                .or_else(|| visible.first())
                .and_then(|index| self.actions.get(*index))
                .cloned();
            if let Some(entry) = entry {
                if entry.item.provider.0 == "picker" {
                    self.select_provider(&entry.item, cx);
                } else {
                    self.close_actions_overlay(cx);
                    self.activate(entry.item, entry.action, cx);
                }
            }
        } else if let Some(item) = self.state.selection.current(&self.state.items).cloned() {
            if item.provider.0 == "picker" {
                self.select_provider(&item, cx);
            } else if self.options.rex.is_some()
                && item.provider.0 == crate::rex::PROVIDER_ID
                && item.payload.get("kind").and_then(serde_json::Value::as_str) == Some("agent")
            {
                self.open_rex_prompt(&item, cx);
            } else {
                self.refresh_actions();
                // Return runs the selection's own first action, not a command
                // the scope happens to publish before it.
                if let Some(entry) = self.selected_actions().first().cloned() {
                    self.activate(entry.item, entry.action, cx);
                }
            }
        }
    }

    fn activate(&mut self, item: Item, action: Action, cx: &mut Context<Self>) {
        if self.activation_in_flight.is_some() {
            return;
        }
        // A provider that publishes a field decides it needs one collected
        // first. Nothing is sent until the dialog is submitted.
        if let Some(field) = self
            .service
            .as_ref()
            .and_then(|service| service.action_input(&item, &action))
        {
            self.open_input(item, action, field, cx);
            return;
        }
        self.activate_with_input(item, action, Default::default(), cx);
    }

    /// Open the provider's dialog. Every word in it is the provider's; the
    /// frontend only knows how to draw a text field and a choice list.
    fn open_input(
        &mut self,
        item: Item,
        action: Action,
        field: crate::ui::service_backend::ServiceActionInput,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        if !field.is_select() {
            self.dialog_input
                .update(cx, |input, cx| input.set_text(String::new(), cx));
        }
        self.pending_input = Some(PendingInput {
            item,
            action,
            field,
            index: 0,
        });
        cx.notify();
    }

    /// Submit the pending dialog: collect the value, then send the action the
    /// provider asked for. A published confirmation still stages first.
    fn submit_input(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_input.take() else {
            return;
        };
        let problem = |label: &str, empty: bool| {
            if empty {
                format!("{label} is required.")
            } else {
                format!("{label} has no choices.")
            }
        };
        let value = if pending.field.is_select() {
            match pending.field.options.get(pending.index) {
                Some(option) => option.value.clone(),
                None => {
                    self.error = Some(problem(&pending.field.label, false));
                    self.pending_input = Some(pending);
                    cx.notify();
                    return;
                }
            }
        } else {
            let text = self.dialog_input.read(cx).text().trim().to_owned();
            if text.is_empty() {
                self.error = Some(problem(&pending.field.label, true));
                self.pending_input = Some(pending);
                cx.notify();
                return;
            }
            text
        };
        let mut input = std::collections::BTreeMap::new();
        input.insert(pending.field.id.clone(), value);
        self.activate_with_input(pending.item, pending.action, input, cx);
    }

    /// Dismiss the dialog without sending anything.
    fn cancel_input(&mut self, cx: &mut Context<Self>) -> bool {
        if self.pending_input.take().is_none() {
            return false;
        }
        self.error = None;
        cx.notify();
        true
    }

    /// Move the highlight in a choice dialog. A text field keeps the caret keys.
    fn move_input(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let Some(pending) = self.pending_input.as_mut() else {
            return false;
        };
        let count = pending.field.options.len();
        if !pending.field.is_select() || count == 0 {
            return true;
        }
        let len = count as isize;
        pending.index = (pending.index as isize + delta).rem_euclid(len) as usize;
        cx.notify();
        true
    }

    fn activate_with_input(
        &mut self,
        item: Item,
        action: Action,
        input: std::collections::BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if self.activation_in_flight.is_some() {
            return;
        }
        // A row that publishes a web page opens it in the native panel instead
        // of the browser. If WebKit or the AppKit host is unavailable, fall
        // through to the provider's ordinary Open action.
        let primary = self
            .item_actions(&item)
            .first()
            .is_some_and(|first| first.id == action.id);
        if let Some(url) = web_search_url(&item, primary)
            && self.show_web_preview(url, cx)
        {
            self.error = None;
            cx.notify();
            return;
        }
        if let Some(service) = &mut self.service {
            match service.activate(&item, &action, input) {
                Ok(Some(request)) => {
                    self.activation_in_flight = Some(request);
                    self.activation_anchor = Some((
                        item.provider.0.clone(),
                        item.id.0.clone(),
                        action.id.0.clone(),
                    ));
                    self.error = None;
                }
                // A provider-published prompt was staged. No operation is sent
                // until the user confirms; `on_confirm` performs the invoke.
                Ok(None) => self.error = None,
                Err(error) => self.error = Some(error),
            }
            cx.notify();
            return;
        }
        let Some(provider) = self
            .coordinator
            .as_ref()
            .and_then(|c| c.registry.get(&item.provider))
        else {
            return;
        };
        self.activation_serial = self.activation_serial.wrapping_add(1);
        let activation_serial = self.activation_serial;
        self.activation_in_flight = Some(activation_serial);
        self.activation_anchor = Some((
            item.provider.0.clone(),
            item.id.0.clone(),
            action.id.0.clone(),
        ));
        let cancellation = CancellationToken::default();
        self.activation_cancellation = Some(cancellation.clone());
        self.error = None;
        self.paste_error = None;
        cx.notify();
        let Some(history) = self.history.clone() else {
            return;
        };
        let query = self.state.query.clone();
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    provider
                        .activate_with_cancellation(&item, &action, &cancellation)
                        .inspect(|_| {
                            if !provider.records_usage() {
                                return;
                            }
                            let _ = history.record(&UsageEvent {
                                query,
                                provider: item.provider.clone(),
                                item: item.id.clone(),
                                action: action.id.clone(),
                                timestamp: std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs() as i64,
                            });
                        })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !should_apply_activation(
                    activation_serial,
                    this.activation_in_flight.unwrap_or_default(),
                ) {
                    return;
                }
                this.activation_in_flight = None;
                this.activation_anchor = None;
                this.activation_cancellation = None;
                match result {
                    Ok(outcome) => this.apply_action_outcome(outcome, cx),
                    Err(error) => {
                        this.error = Some(error.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn preview_available(&self) -> bool {
        if self.has_preview() {
            return true;
        }
        let Some(item) = self.state.selection.current(&self.state.items) else {
            return false;
        };
        if item.provider.0 == "apps" {
            return false;
        }
        if let Some(service) = &self.service {
            service.has_details
                && service
                    .details_available
                    .get(&(item.provider.0.clone(), item.id.0.clone()))
                    .copied()
                    .unwrap_or(false)
        } else {
            self.coordinator
                .as_ref()
                .and_then(|coordinator| coordinator.registry.get(&item.provider))
                .is_some_and(|provider| provider.supports_preview(item))
        }
    }

    fn symbol_key(name: &str, theme: &Theme, scale: f32) -> (String, u32, [u8; 3]) {
        let pixel_size = (17.85 * crate::ui::UI_SCALE * scale).ceil().max(1.) as u32;
        let rgba: gpui::Rgba = theme.symbol.into();
        let rgb = [
            (rgba.r * 255.).round().clamp(0., 255.) as u8,
            (rgba.g * 255.).round().clamp(0., 255.) as u8,
            (rgba.b * 255.).round().clamp(0., 255.) as u8,
        ];
        (name.to_owned(), pixel_size, rgb)
    }

    fn request_symbol(
        &mut self,
        name: &str,
        theme: &Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Option<Arc<gpui::RenderImage>> {
        let key = Self::symbol_key(name, theme, scale);
        if let Some(image) = self.symbol_cache.get(&key) {
            return Some(image.clone());
        }
        if self.symbol_failed.contains(&key) || !self.symbol_loading.insert(key.clone()) {
            return None;
        }
        let (name_owned, pixel_size, rgb) = key.clone();
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let pixels =
                cx.background_executor()
                    .spawn(async move {
                        crate::macos::symbols::symbol_pixels(&name_owned, pixel_size, rgb)
                    })
                    .await;
            let _ = this.update(cx, |this, cx| {
                this.symbol_loading.remove(&key);
                let buffer = pixels.and_then(|pixels| {
                    image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.bgra)
                });
                if let Some(buffer) = buffer {
                    if this.symbol_cache.len() >= 256 {
                        this.symbol_cache.clear();
                    }
                    let image = Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buffer)]));
                    this.symbol_cache.insert(key, image);
                } else {
                    this.symbol_failed.insert(key);
                }
                cx.notify();
            });
        })
        .detach();
        None
    }
}

impl Focusable for Launcher {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The anchor only matters while the view is waiting: every path that
        // ends the wait clears activation_in_flight and repaints, so the row
        // spinner goes with it on the next frame.
        if self.activation_in_flight.is_none() {
            self.activation_anchor = None;
        }
        self.refresh_preview(cx);
        for image in self.preview_images.take_evicted() {
            cx.drop_image(image, Some(window));
        }
        if self.preview.is_some()
            && let Some(started) = self.preview_started.take()
        {
            let span = self
                .preview_span
                .clone()
                .unwrap_or_else(tracing::Span::none);
            span.in_scope(|| {
                tracing::debug!(
                    stage = "ui_render_wait",
                    duration_ms = self
                        .preview_applied_at
                        .take()
                        .map(|applied| applied.elapsed().as_secs_f64() * 1000.),
                    elapsed_ms = started.elapsed().as_secs_f64() * 1000.,
                    "preview render callback reached"
                )
            });
        }

        // Keep scope placeholders and the symbol cache in step with the view.
        let placeholder = self.search_placeholder();
        self.search_input
            .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
        if let Some(pending) = self.pending_input.as_ref() {
            let placeholder = pending
                .field
                .placeholder
                .clone()
                .or_else(|| {
                    let label = pending.field.label.trim();
                    (!label.is_empty()).then(|| label.to_lowercase())
                })
                .unwrap_or_default();
            self.dialog_input
                .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
        }
        let scale = window.scale_factor();
        if (scale - self.symbol_scale).abs() > 0.01 {
            self.symbol_scale = scale;
            self.symbol_cache.clear();
            self.symbol_loading.clear();
            self.symbol_failed.clear();
            crate::macos::symbols::clear_cache();
        }

        self.resize_window(window);
        let mut theme = self.theme.clone();
        if crate::macos::increase_contrast() {
            theme.muted = theme.foreground;
        }
        self.search_input
            .update(cx, |input, cx| input.set_theme(theme.clone(), cx));
        self.dialog_input
            .update(cx, |input, cx| input.set_theme(theme.clone(), cx));
        self.actions_input
            .update(cx, |input, cx| input.set_theme(theme.clone(), cx));
        let state = self.state.screen.clone();
        let rex_prompt = self.rex_prompt.clone();
        let rex_colors = RexColors::from_handle(self.options.rex.as_ref(), &theme);
        let confirmation = self
            .service
            .as_ref()
            .and_then(|service| service.pending_confirmation.clone());

        if state == Some(Screen::Output) {
            window.focus(&self.focus_handle);
        }
        // The provider dialog is the innermost focus. Next comes the actions
        // overlay's filter field; closing it returns typing to the main search.
        if self.pending_input.is_some() {
            window.focus(&self.dialog_input.read(cx).focus_handle(cx));
            self.dialog_was_focused = true;
        } else {
            if self.dialog_was_focused {
                self.dialog_was_focused = false;
                window.focus(&self.search_input.read(cx).focus_handle(cx));
            }
            if state == Some(Screen::Actions) && confirmation.is_none() {
                window.focus(&self.actions_input.read(cx).focus_handle(cx));
                self.actions_was_focused = true;
            } else if self.actions_was_focused {
                self.actions_was_focused = false;
                window.focus(&self.search_input.read(cx).focus_handle(cx));
            }
        }

        let selected = self
            .state
            .selection
            .selected()
            .map(|(p, i)| (p.to_string(), i.to_string()));
        let items = self.state.items.clone();
        let actions = self.actions.clone();
        let action_index = self.state.action_index;
        let actions_query = self.actions_query.clone();
        let running_anchor = self.activation_anchor.clone();
        let visible_error = self.visible_error().cloned();
        let actions_open = state == Some(Screen::Actions)
            && self.pending_input.is_none()
            && confirmation.is_none();
        let show_icons = self.options.show_icons;
        let preview_available = self.preview_available();

        // Resolve native SF Symbols for the visible rows before building the
        // virtualized list so no AppKit work happens inside its closure.
        let service_icon_sources = self
            .service
            .as_ref()
            .map(|service| service.icon_sources.clone())
            .unwrap_or_default();
        let mut symbol_images: HashMap<(String, String), Arc<gpui::RenderImage>> = HashMap::new();
        let mut app_empty_slots: HashSet<(String, String)> = HashSet::new();
        let icon_generation = self.state.generation;
        let visible_icon_count = visible_result_count(items.len());
        let mut icon_range: Vec<usize> = self
            .icon_viewport
            .as_ref()
            .filter(|(generation, _)| *generation == icon_generation)
            .map(|(_, range)| range.clone())
            .unwrap_or(0..visible_icon_count.min(items.len()))
            .filter(|index| *index < items.len())
            .collect();
        if let Some(selected_index) = selected_result_index(&items, &self.state.selection)
            && selected_index < items.len()
            && !icon_range.contains(&selected_index)
        {
            icon_range.push(selected_index);
        }
        for index in icon_range {
            let item = &items[index];
            let image_key = service_icon_sources
                .get(&(item.provider.0.clone(), item.id.0.clone()))
                .map(PathBuf::from)
                .or_else(|| match &item.icon {
                    Some(crate::core::IconDescriptor::ApplicationBundle(path)) => {
                        Some(path.clone())
                    }
                    _ => None,
                });
            if image_key
                .as_ref()
                .is_some_and(|key| self.icon_cache.contains_key(key))
            {
                continue;
            }
            let key = (item.provider.0.clone(), item.id.0.clone());
            if let Some(crate::core::IconDescriptor::ApplicationBundle(path)) = &item.icon
                && !self.icon_failed.contains(path)
            {
                // Loading or not-yet-started: keep the 25.5 pt slot empty so the
                // title does not jump.
                app_empty_slots.insert(key);
                continue;
            }
            let symbol_name = if item.provider.0 == "rex" {
                item.payload
                    .get("symbol")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            } else if item.provider.0 == "apps" {
                Some("app".to_owned())
            } else {
                row_meta::item_symbol(item)
            };
            if let Some(name) = symbol_name
                && let Some(image) = self.request_symbol(&name, &theme, scale, cx)
            {
                symbol_images.insert(key, image);
            }
        }

        if state == Some(Screen::RexPrompt)
            && let Some(prompt) = &rex_prompt
        {
            let text = self.search_input.read(cx).text();
            for row in rex_prompt_rows(prompt, &text) {
                let key = ("rex-prompt".to_owned(), format!("rex-prompt:{}", row.id));
                if let Some(image) = self.request_symbol(row.symbol, &theme, scale, cx) {
                    symbol_images.insert(key, image);
                }
            }
        }

        let mut root = div()
            .key_context(if state == Some(Screen::Output) {
                "Launcher LauncherOutput"
            } else {
                "Launcher"
            })
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_move_up))
            .on_action(cx.listener(Self::on_move_down))
            .on_action(cx.listener(Self::on_confirm))
            .on_action(cx.listener(Self::on_actions))
            .on_action(cx.listener(Self::on_provider_picker))
            .on_action(cx.listener(Self::on_next_action))
            .on_action(cx.listener(Self::on_escape))
            .on_action(cx.listener(Self::on_copy_output))
            .on_action(cx.listener(Self::on_toggle_preview))
            .on_action(cx.listener(Self::on_toggle_agents))
            .on_action(cx.listener(Self::on_open_in_app))
            .on_action(cx.listener(Self::on_close_agent))
            .on_action(cx.listener(Self::on_scroll_preview_up))
            .on_action(cx.listener(Self::on_scroll_preview_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.drag_start = None;
                }),
            )
            .debug_selector(|| "launcher-container".into())
            .relative()
            .flex()
            .flex_col()
            .w(px(self.effective_width()))
            .h_full()
            .overflow_hidden()
            .rounded(px(WINDOW_RADIUS))
            .font_family("Menlo")
            .text_size(px(13.))
            .line_height(px(15.))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .debug_selector(|| "launcher-header".into())
                    .h(px(HEADER_H))
                    .flex_shrink_0()
                    .px(px(12.))
                    .pt(px(11.))
                    .border_b_1()
                    .border_color(theme.divider)
                    .child(
                        div()
                            .debug_selector(|| "search-field".into())
                            .h(px(29.))
                            .w_full()
                            .child(self.search_input.clone()),
                    ),
            );

        // ── Confirmation and provider input blocks ──────────────────────────
        let mut inline_blocks: Vec<gpui::AnyElement> = Vec::new();
        if state.is_some()
            && let Some(pending) = &confirmation
        {
            let confirm_view = cx.entity().downgrade();
            let cancel_view = cx.entity().downgrade();
            let apply_hint = div()
                .debug_selector(|| "service-confirmation-apply".into())
                .h(px(24.))
                .flex()
                .items_center()
                .cursor(gpui::CursorStyle::PointingHand)
                .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                    let _ =
                        confirm_view.update(cx, |this, cx| this.on_confirm(&Confirm, window, cx));
                })
                .child(hint_group_colored(
                    "Apply",
                    &["↵"],
                    theme.on_selection,
                    theme.on_selection,
                    theme.on_selection,
                ));
            let cancel_hint = div()
                .debug_selector(|| "service-confirmation-cancel".into())
                .h(px(24.))
                .flex()
                .items_center()
                .cursor(gpui::CursorStyle::PointingHand)
                .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                    let _ = cancel_view.update(cx, |this, cx| this.on_escape(&Escape, window, cx));
                })
                .child(hint_group_colored(
                    "Cancel",
                    &["Esc"],
                    theme.on_selection,
                    theme.on_selection,
                    theme.on_selection,
                ));
            inline_blocks.push(
                div()
                    .debug_selector(|| "service-confirmation".into())
                    .mx(px(8.))
                    .mt(px(8.))
                    .px(px(8.))
                    .py(px(8.))
                    .flex_shrink_0()
                    .rounded(px(ROW_RADIUS))
                    .border_1()
                    .border_color(theme.divider)
                    .bg(theme.selection)
                    .text_color(theme.on_selection)
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .id("service-confirmation-message")
                            .debug_selector(|| "service-confirmation-prompt".into())
                            .max_h(px(128.))
                            .overflow_y_scroll()
                            .text_size(px(13.))
                            .line_height(px(17.))
                            .text_color(theme.on_selection)
                            .child(pending.prompt.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .text_size(px(13.))
                            .line_height(px(15.))
                            .text_color(theme.on_selection)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(pending.action.title.clone()),
                            )
                            .child(apply_hint)
                            .child(cancel_hint),
                    )
                    .into_any_element(),
            );
        }

        if state.is_some()
            && let Some(pending) = self.pending_input.as_ref()
        {
            let field = pending.field.clone();
            let chosen = pending.index;
            let dialog_input = self.dialog_input.clone();
            let empty = dialog_input.read(cx).text().trim().is_empty();
            let view = cx.entity().downgrade();
            let mut panel = div()
                .debug_selector(|| "service-input-dialog".into())
                .mx(px(8.))
                .mt(px(8.))
                .p(px(12.))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(8.))
                .rounded(px(ROW_RADIUS))
                .border_1()
                .border_color(theme.divider)
                .bg(theme.background)
                .child(
                    div()
                        .id("service-input-title")
                        .debug_selector(|| "service-input-title".into())
                        .text_size(px(16.))
                        .line_height(px(19.))
                        .text_color(theme.foreground)
                        .child(field.title.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "service-input-label".into())
                        .text_size(px(13.))
                        .line_height(px(15.))
                        .text_color(theme.muted)
                        .child(field.label.clone()),
                );
            if field.is_select() {
                for (index, option) in field.options.iter().enumerate().take(6) {
                    let selected = index == chosen;
                    let view = view.clone();
                    panel = panel.child(
                        div()
                            .debug_selector(move || format!("service-input-option-{index}"))
                            .flex()
                            .items_center()
                            .h(px(ROW_H))
                            .px(px(8.))
                            .rounded(px(6.))
                            .bg(if selected {
                                theme.selection
                            } else {
                                gpui::transparent_black()
                            })
                            .text_size(px(14.))
                            .line_height(px(16.))
                            .text_color(if selected {
                                theme.on_selection
                            } else {
                                theme.foreground
                            })
                            .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    if let Some(pending) = this.pending_input.as_mut() {
                                        pending.index = index;
                                    }
                                    cx.notify();
                                });
                            })
                            .child(option.label.clone()),
                    );
                }
                if field.options.len() > 6 {
                    panel = panel.child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(13.))
                            .text_color(theme.muted)
                            .child(format!("{} more…", field.options.len() - 6)),
                    );
                }
            } else {
                let mut field_box = div()
                    .h(px(34.))
                    .w_full()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.divider)
                    .bg(theme.background)
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .child(dialog_input);
                if empty {
                    field_box = field_box.debug_selector(|| "service-input-placeholder".into());
                }
                panel = panel.child(field_box);
            }
            let submit_view = cx.entity().downgrade();
            let cancel_view = cx.entity().downgrade();
            inline_blocks.push(
                panel
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .text_size(px(13.))
                            .line_height(px(15.))
                            .child(
                                div()
                                    .debug_selector(|| "service-input-submit".into())
                                    .h(px(24.))
                                    .flex()
                                    .items_center()
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                                        let _ = submit_view.update(cx, |this, cx| {
                                            this.on_confirm(&Confirm, window, cx)
                                        });
                                    })
                                    .child(hint_group_colored(
                                        &field.submit_label,
                                        &["↵"],
                                        theme.foreground,
                                        theme.foreground,
                                        theme.muted,
                                    )),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "service-input-cancel".into())
                                    .h(px(24.))
                                    .flex()
                                    .items_center()
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                                        let _ = cancel_view.update(cx, |this, cx| {
                                            this.on_escape(&Escape, window, cx)
                                        });
                                    })
                                    .child(hint_group_colored(
                                        "Cancel",
                                        &["Esc"],
                                        theme.foreground,
                                        theme.foreground,
                                        theme.muted,
                                    )),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // ── Body ────────────────────────────────────────────────────────────
        if state == Some(Screen::RexPrompt) {
            let body_height = BODY_H;
            let list_width = self.base_width();
            let text = self.search_input.read(cx).text();
            let mut left = div()
                .w(px(list_width))
                .h(px(body_height))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .overflow_hidden();
            if let Some(prompt) = &rex_prompt {
                let rows = rex_prompt_rows(prompt, &text);
                let metas: Vec<Option<String>> = rows.iter().map(|row| row.meta.clone()).collect();
                let meta_column = meta_column_width(
                    metas.iter().filter_map(|meta| meta.as_deref()),
                    list_width - ROW_X * 2.,
                );
                let selected_index = prompt.selected.min(rows.len().saturating_sub(1));
                for (index, row) in rows.iter().enumerate() {
                    let item = Item {
                        id: ItemId(format!("rex-prompt:{}", row.id)),
                        provider: ProviderId("rex-prompt".into()),
                        title: row.title.clone(),
                        subtitle: row.meta.clone(),
                        keywords: Vec::new(),
                        icon: Some(crate::core::IconDescriptor::Text("•".into())),
                        score: 0.0,
                        payload: serde_json::json!({"symbol": row.symbol}),
                    };
                    let selected = index == selected_index;
                    let symbol_image = symbol_images
                        .get(&(item.provider.0.clone(), item.id.0.clone()))
                        .cloned();
                    let view = cx.entity().downgrade();
                    let row_index = index;
                    left = left.child(
                        div()
                            .w_full()
                            .px(px(ROW_X))
                            .h(px(ROW_H))
                            .id(("rex-prompt-row", index))
                            .child(
                                result_row(
                                    &item,
                                    selected,
                                    false,
                                    &theme,
                                    None,
                                    symbol_image,
                                    show_icons,
                                    row.meta.clone(),
                                    meta_column,
                                    false,
                                    None,
                                    None,
                                )
                                .h_full(),
                            )
                            .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    if event.click_count == 2 {
                                        this.activate_rex_prompt_row(row_index, window, cx);
                                    } else if let Some(prompt) = this.rex_prompt.as_mut() {
                                        prompt.selected = row_index;
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                }
            }
            let body = div()
                .debug_selector(|| "launcher-body".into())
                .w_full()
                .h(px(body_height))
                .flex_shrink_0()
                .flex()
                .overflow_hidden()
                .child(left)
                .child(self.rex_prompt_panel(body_height, &theme));
            root = root.child(body);
        } else if state == Some(Screen::Output) {
            if let Some((title, text)) = &self.output {
                root = root.child(
                    div()
                        .h(px(BODY_H))
                        .w_full()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .h(px(24.))
                                .px(px(12.))
                                .flex()
                                .items_center()
                                .text_size(px(13.))
                                .line_height(px(15.))
                                .text_color(theme.muted)
                                .child(title.clone()),
                        )
                        .child(
                            div()
                                .id("command-output")
                                .mx(px(12.))
                                .my(px(12.))
                                .h(px(336.))
                                .flex_shrink_0()
                                .rounded(px(ROW_RADIUS))
                                .border_1()
                                .border_color(theme.divider)
                                .p(px(12.))
                                .overflow_y_scroll()
                                .track_scroll(&self.output_scroll)
                                .font_family("Menlo")
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(theme.foreground)
                                .child(text.clone()),
                        ),
                );
            }
        } else {
            let body_height = if self.is_filmstrip() {
                self.strip_geometry().band()
            } else {
                BODY_H
            };
            let list_width = if self.is_filmstrip() {
                self.strip_geometry().width()
            } else {
                self.base_width()
            };
            let mut left = div()
                .w(px(list_width))
                .h(px(body_height))
                .flex_shrink_0()
                .relative()
                .flex()
                .flex_col()
                .overflow_hidden();
            // Confirmation/provider-input blocks sit inline above the list so
            // the fixed 474 shell never grows and the list clips below them.
            for block in inline_blocks {
                left = left.child(block);
            }
            if items.is_empty() {
                let error = visible_error.clone();
                let message = error.clone().unwrap_or_else(|| {
                    if self.state.searching {
                        "Searching…"
                    } else {
                        "No results"
                    }
                    .into()
                });
                let mut empty = div()
                    .flex_1()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .line_height(px(17.))
                    .text_color(theme.muted)
                    .child(message);
                if error.is_some() {
                    empty = empty.debug_selector(|| "launcher-error".into());
                }
                left = left.child(empty);
            } else if self.is_filmstrip() {
                if let Some(error) = &visible_error {
                    left = left.child(
                        div()
                            .debug_selector(|| "launcher-error".into())
                            .absolute()
                            .top(px(0.))
                            .left(px(0.))
                            .w_full()
                            .h(px(24.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(theme.error)
                            .truncate()
                            .child(error.clone()),
                    );
                }
                left = left.child(self.filmstrip_body(&theme, cx));
            } else {
                let mut decoration_height = 0.;
                if let Some(error) = &visible_error {
                    left = left.child(
                        div()
                            .debug_selector(|| "launcher-error".into())
                            .h(px(24.))
                            .w_full()
                            .flex_shrink_0()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(theme.error)
                            .truncate()
                            .child(error.clone()),
                    );
                    decoration_height += 24.;
                }
                let capacity = if decoration_height > 0. {
                    ((BODY_H - decoration_height) / ROW_H).floor() as usize
                } else {
                    MAX_VISIBLE_RESULTS
                };
                let visible_count = visible_result_count(items.len()).min(capacity).max(1);
                let row_width = list_width - ROW_X * 2.;
                let metas: Vec<Option<String>> = items
                    .iter()
                    .map(|item| {
                        if item.provider.0 == "rex" {
                            item.payload
                                .get("dirShort")
                                .and_then(serde_json::Value::as_str)
                                .filter(|meta| !meta.is_empty())
                                .map(str::to_owned)
                        } else {
                            row_meta(item)
                        }
                    })
                    .collect();
                let meta_range = self
                    .icon_viewport
                    .as_ref()
                    .filter(|(generation, _)| *generation == icon_generation)
                    .map(|(_, range)| range.clone())
                    .filter(|range| !range.is_empty() && range.end <= metas.len())
                    .unwrap_or(0..visible_count.min(items.len()));
                let meta_column = meta_column_width(
                    meta_range
                        .clone()
                        .filter_map(|index| metas.get(index).and_then(|meta| meta.as_deref())),
                    row_width,
                );
                let row_theme = theme.clone();
                let selected_for_rows = selected.clone();
                let running_for_rows = running_anchor.clone();
                let rex_colors_for_rows = rex_colors;
                let rows_view = cx.entity().downgrade();
                let items_for_list = items.clone();
                let icon_images = self.icon_cache.clone();
                let symbol_images_for_list = symbol_images.clone();
                let app_empty_for_list = app_empty_slots.clone();
                let service_icon_sources_for_list = service_icon_sources.clone();
                let list_for_click = cx.entity().downgrade();
                let list = uniform_list(
                    "launcher-results",
                    items_for_list.len(),
                    move |range, _, cx| {
                        let _ = rows_view.update(cx, |this, cx| {
                            if this.state.generation == icon_generation
                                && this.state.screen != Some(Screen::Output)
                            {
                                this.icon_viewport = Some((icon_generation, range.clone()));
                                this.schedule_icon_loads(cx);
                            }
                        });
                        range
                            .map(|index| {
                                let item = &items_for_list[index];
                                let is_selected =
                                    selected_for_rows.as_ref().is_some_and(|(p, id)| {
                                        p == &item.provider.0 && id == &item.id.0
                                    });
                                let is_rex_agent = item.provider.0 == "rex"
                                    && item.payload.get("kind").and_then(serde_json::Value::as_str)
                                        == Some("agent");
                                let agent_working = is_rex_agent
                                    && item
                                        .payload
                                        .get("working")
                                        .and_then(serde_json::Value::as_bool)
                                        == Some(true);
                                let busy = item
                                    .payload
                                    .get("busy")
                                    .and_then(serde_json::Value::as_bool)
                                    == Some(true);
                                let is_running =
                                    running_for_rows.as_ref().is_some_and(|(p, id, _)| {
                                        p == &item.provider.0 && id == &item.id.0
                                    }) || agent_working
                                        || busy;
                                let image_key = service_icon_sources_for_list
                                    .get(&(item.provider.0.clone(), item.id.0.clone()))
                                    .map(PathBuf::from)
                                    .or_else(|| match &item.icon {
                                        Some(crate::core::IconDescriptor::ApplicationBundle(
                                            path,
                                        )) => Some(path.clone()),
                                        _ => None,
                                    });
                                let image =
                                    image_key.and_then(|key| icon_images.get(&key).cloned());
                                let item_key = (item.provider.0.clone(), item.id.0.clone());
                                let symbol_image = symbol_images_for_list.get(&item_key).cloned();
                                let app_slot_empty = app_empty_for_list.contains(&item_key);
                                let meta = metas.get(index).cloned().flatten();
                                let agent_title_color = if is_rex_agent && !is_selected {
                                    let self_modify = item
                                        .payload
                                        .get("selfModify")
                                        .and_then(serde_json::Value::as_bool)
                                        == Some(true);
                                    let finished = item
                                        .payload
                                        .get("finishedAgent")
                                        .and_then(serde_json::Value::as_bool)
                                        == Some(true);
                                    let blocked = item
                                        .payload
                                        .get("blocked")
                                        .and_then(serde_json::Value::as_bool)
                                        == Some(true);
                                    if self_modify {
                                        Some(rex_colors_for_rows.self_modify)
                                    } else if finished {
                                        Some(rex_colors_for_rows.finished_agent)
                                    } else if blocked {
                                        Some(rex_colors_for_rows.blocked_agent)
                                    } else if agent_working {
                                        Some(rex_colors_for_rows.working)
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                let agent_spinner_color =
                                    if is_rex_agent && (agent_working || is_running) {
                                        let self_modify = item
                                            .payload
                                            .get("selfModify")
                                            .and_then(serde_json::Value::as_bool)
                                            == Some(true);
                                        if self_modify {
                                            Some(rex_colors_for_rows.self_modify)
                                        } else if agent_working {
                                            Some(rex_colors_for_rows.working)
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    };
                                let view = list_for_click.clone();
                                let item_for_click = item.clone();
                                div()
                                    .w_full()
                                    .px(px(ROW_X))
                                    .h(px(ROW_H))
                                    .id(("result-row", index))
                                    .child(
                                        result_row(
                                            item,
                                            is_selected,
                                            is_running,
                                            &row_theme,
                                            image,
                                            symbol_image,
                                            show_icons,
                                            meta,
                                            meta_column,
                                            app_slot_empty,
                                            agent_title_color,
                                            agent_spinner_color,
                                        )
                                        .h_full(),
                                    )
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        move |event, window, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                if this.state.searching
                                                    || this.state.screen == Some(Screen::Actions)
                                                    || this.pending_input.is_some()
                                                {
                                                    return;
                                                }
                                                if this.service.as_ref().is_some_and(|service| {
                                                    service.pending_confirmation.is_some()
                                                }) {
                                                    return;
                                                }
                                                this.state.select_item(&item_for_click);
                                                this.refresh_actions();
                                                this.drag_start =
                                                    Some((item_for_click.clone(), event.position));
                                                window.focus(
                                                    &this.search_input.read(cx).focus_handle(cx),
                                                );
                                                if event.click_count == 2 {
                                                    this.on_confirm(&Confirm, window, cx);
                                                }
                                                cx.notify();
                                            });
                                        },
                                    )
                            })
                            .collect::<Vec<_>>()
                    },
                )
                .h(px(visible_count as f32 * ROW_H))
                .w_full()
                .flex_shrink_0()
                .track_scroll(self.list_scroll.clone());
                left = left.child(list);
            }
            let mut body = div()
                .debug_selector(|| "launcher-body".into())
                .w_full()
                .h(px(body_height))
                .flex_shrink_0()
                .flex()
                .overflow_hidden()
                .child(left);
            if !self.is_filmstrip() && self.has_preview() {
                body = body.child(self.preview_panel(body_height));
            }
            root = root.child(body);
        }

        // ── Footer ──────────────────────────────────────────────────────────
        let selected_position = selected_result_index(&self.state.items, &self.state.selection)
            .map(|index| format!("{}/{}", index + 1, self.state.items.len()));
        let status = if self.state.searching {
            Some(("Searching…".to_owned(), theme.muted))
        } else if self.activation_in_flight.is_some() {
            Some(("Running…".to_owned(), theme.muted))
        } else if let Some(error) = &visible_error
            && items.is_empty()
        {
            Some((error.clone(), theme.error))
        } else if state != Some(Screen::RexPrompt)
            && let Some(rex_status) = &self.rex_status
        {
            Some((rex_status.clone(), theme.muted))
        } else {
            None
        };
        let hint_view = cx.entity().downgrade();
        let mut left_cluster = div().flex().items_center().gap(px(12.)).min_w_0();
        let mut left_width = 0.;
        if state == Some(Screen::Output) {
            let mut back = footer_hint_group("Back", &["Esc"], &theme);
            let view = hint_view.clone();
            back = back.cursor(gpui::CursorStyle::PointingHand).on_mouse_down(
                gpui::MouseButton::Left,
                move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.on_escape(&Escape, window, cx));
                },
            );
            left_cluster = left_cluster.child(back);
            left_width += footer_hint_width("Back", &["Esc".to_owned()]);
        } else if state == Some(Screen::RexPrompt)
            && let Some(prompt) = &rex_prompt
        {
            let count = rex_prompt_rows(prompt, &self.search_input.read(cx).text())
                .len()
                .max(1);
            let position = format!("{}/{}", prompt.selected.min(count - 1) + 1, count);
            left_cluster = left_cluster.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .line_height(px(15.))
                    .text_color(theme.foreground)
                    .child(position.clone()),
            );
            left_width += text_width(&position, 13.);
        } else if let Some(count) = &selected_position {
            left_cluster = left_cluster.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .line_height(px(15.))
                    .text_color(theme.foreground)
                    .child(count.clone()),
            );
            left_width += text_width(count, 13.);
        }
        if let Some((text, color)) = status {
            if left_width > 0. {
                left_width += 12.;
            }
            let width = text_width(&text, 13.).min(self.effective_width() * 0.5);
            left_cluster = left_cluster.child(
                div()
                    .max_w(px(self.effective_width() * 0.5))
                    .truncate()
                    .text_size(px(13.))
                    .line_height(px(15.))
                    .text_color(color)
                    .child(text),
            );
            left_width += width;
        }

        let mut hints: Vec<FooterHintSpec> = Vec::new();
        if state == Some(Screen::Output) {
            hints.push(FooterHintSpec::new(
                "Copy",
                &["⌘", "C"],
                Some(HintAction::Copy),
                true,
            ));
        } else if state == Some(Screen::RexPrompt) {
            hints.push(FooterHintSpec::new(
                "Back",
                &["Esc"],
                Some(HintAction::Escape),
                true,
            ));
            hints.push(FooterHintSpec::new(
                "Show",
                &["⌘", "↩"],
                Some(HintAction::OpenInApp),
                true,
            ));
            hints.push(FooterHintSpec::new(
                "Close",
                &["⌘", "W"],
                Some(HintAction::CloseAgent),
                true,
            ));
        } else if self.is_palette_strip() {
            hints.push(FooterHintSpec::new("Browse", &["←", "→"], None, false));
            hints.push(FooterHintSpec::new(
                "Apply",
                &["↵"],
                Some(HintAction::Confirm),
                false,
            ));
            hints.push(FooterHintSpec::new(
                "Actions",
                &["⌘", "K"],
                Some(HintAction::ToggleActions),
                true,
            ));
        } else if self.is_filmstrip() {
            hints.push(FooterHintSpec::new("Browse", &["←", "→"], None, false));
            hints.push(FooterHintSpec::new(
                "Set",
                &["↵"],
                Some(HintAction::Confirm),
                false,
            ));
            hints.push(FooterHintSpec::new(
                "Actions",
                &["⌘", "K"],
                Some(HintAction::ToggleActions),
                true,
            ));
        } else {
            if preview_available {
                hints.push(FooterHintSpec::new(
                    "Preview",
                    &["⇧", "⌘", "P"],
                    Some(HintAction::TogglePreview),
                    false,
                ));
            }
            hints.push(FooterHintSpec::new(
                "Actions",
                &["⌘", "K"],
                Some(HintAction::ToggleActions),
                true,
            ));
        }
        let available = (self.effective_width() - 24. - left_width - 16.).max(0.);
        let mut accepted = vec![false; hints.len()];
        let mut used_right = 0.;
        for index in (0..hints.len()).rev() {
            let width = footer_hint_width(&hints[index].label, &hints[index].keys);
            let extra = if used_right > 0. { 16. + width } else { width };
            if hints[index].always || used_right + extra <= available {
                used_right += extra;
                accepted[index] = true;
            }
        }
        let mut right_cluster = div().flex().items_center().gap(px(16.)).flex_shrink_0();
        for (hint, accepted) in hints.into_iter().zip(accepted) {
            if !accepted {
                continue;
            }
            let key_refs: Vec<&str> = hint.keys.iter().map(String::as_str).collect();
            let mut group = footer_hint_group(&hint.label, &key_refs, &theme);
            if let Some(action) = hint.action {
                let view = hint_view.clone();
                group = group.cursor(gpui::CursorStyle::PointingHand).on_mouse_down(
                    gpui::MouseButton::Left,
                    move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| match action {
                            HintAction::ToggleActions => this.on_actions(&OpenActions, window, cx),
                            HintAction::TogglePreview => {
                                this.on_toggle_preview(&TogglePreview, window, cx)
                            }
                            HintAction::Confirm => this.on_confirm(&Confirm, window, cx),
                            HintAction::Copy => this.on_copy_output(&CopyOutput, window, cx),
                            HintAction::Escape => this.on_escape(&Escape, window, cx),
                            HintAction::OpenInApp => this.on_open_in_app(&OpenInApp, window, cx),
                            HintAction::CloseAgent => this.on_close_agent(&CloseAgent, window, cx),
                        });
                    },
                );
            }
            right_cluster = right_cluster.child(group);
        }
        root = root.child(
            div()
                .debug_selector(|| "launcher-footer".into())
                .h(px(FOOTER_H))
                .flex_shrink_0()
                .border_t_1()
                .border_color(theme.divider)
                .px(px(12.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .child(left_cluster)
                .child(right_cluster),
        );

        // ── Actions overlay ─────────────────────────────────────────────────
        if actions_open {
            let visible = filter_action_indices(&actions, &actions_query);
            let selected_pos = visible
                .iter()
                .position(|index| *index == action_index)
                .unwrap_or(0);
            let start = if visible.len() > MENU_MAX_ROWS {
                selected_pos.saturating_sub(MENU_MAX_ROWS - 1)
            } else {
                0
            };
            let end = (start + MENU_MAX_ROWS).min(visible.len());
            let window_indices: Vec<usize> = if visible.is_empty() {
                Vec::new()
            } else {
                visible[start..end].to_vec()
            };
            let menu_width = MENU_W.min(self.effective_width() - 16.);
            let mut menu = div()
                .id("actions-overlay")
                .debug_selector(|| "actions-overlay".into())
                .absolute()
                .right(px(8.))
                .bottom(px(FOOTER_H + 4.))
                .w(px(menu_width))
                .rounded(px(10.))
                .bg(theme.background)
                .overflow_hidden()
                .flex()
                .flex_col()
                .py(px(MENU_PAD));
            if window_indices.is_empty() {
                menu = menu.child(
                    div()
                        .debug_selector(|| "actions-empty".into())
                        .mx(px(MENU_PAD))
                        .h(px(MENU_ROW_H))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .px(px(8.))
                        .text_size(px(14.))
                        .line_height(px(16.))
                        .text_color(theme.muted)
                        .child("No actions"),
                );
            } else {
                for original in window_indices {
                    let entry = &actions[original];
                    let selected = original == action_index;
                    let running = running_anchor.as_ref().is_some_and(|(p, id, action)| {
                        *p == entry.item.provider.0
                            && *id == entry.item.id.0
                            && *action == entry.action.id.0
                    });
                    let spin_color = if selected {
                        theme.on_selection
                    } else {
                        theme.muted
                    };
                    let mut row = div()
                        .debug_selector(move || format!("action-{original}"))
                        .relative()
                        .mx(px(MENU_PAD))
                        .h(px(MENU_ROW_H))
                        .flex_shrink_0()
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .bg(if selected {
                            theme.selection
                        } else {
                            gpui::transparent_black()
                        })
                        .text_size(px(14.))
                        .line_height(px(16.))
                        .text_color(if selected {
                            theme.on_selection
                        } else {
                            theme.foreground
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(entry.action.title.clone()),
                        );
                    if selected && theme.selection_needs_bar() {
                        row = row.child(
                            div()
                                .absolute()
                                .left(px(0.))
                                .top(px(12.))
                                .bottom(px(12.))
                                .w(px(2.))
                                .rounded_full()
                                .bg(theme.accent),
                        );
                    }
                    if running {
                        row = row.child(
                            div()
                                .debug_selector(|| "action-running".into())
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .child(running_spinner_element(spin_color)),
                        );
                    }
                    let view = hint_view.clone();
                    row = row.on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.state.action_index = original;
                            this.on_confirm(&Confirm, window, cx);
                        });
                    });
                    menu = menu.child(row);
                }
            }
            menu = menu.child(
                div()
                    .h(px(34.))
                    .w_full()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(theme.divider)
                    .flex()
                    .items_center()
                    .px(px(10.))
                    .child(self.actions_input.clone()),
            );
            menu = menu.child(
                div()
                    .debug_selector(|| "actions-border".into())
                    .absolute()
                    .inset_0()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme.divider),
            );
            let close_view = cx.entity().downgrade();
            menu = menu.on_mouse_down_out(move |_, window, cx| {
                let _ = close_view.update(cx, |this, cx| {
                    this.close_actions_overlay(cx);
                    this.error = None;
                    window.focus(&this.search_input.read(cx).focus_handle(cx));
                    cx.notify();
                });
            });
            root = root.child(menu);
        }
        // The 1 pt divider is painted over the opaque root so the 50/384/40
        // shell arithmetic includes the whole 750 × 474 window.
        root = root.child(
            div()
                .debug_selector(|| "launcher-border".into())
                .absolute()
                .inset_0()
                .rounded(px(WINDOW_RADIUS))
                .border(px(BORDER))
                .border_color(theme.divider),
        );
        root
    }
}

/// Centre the window on both axes of `display` for the menu being opened.
fn centered_bounds(display: Bounds<gpui::Pixels>, width: f32, height: f32) -> Bounds<gpui::Pixels> {
    let width_px = px(width);
    let height_px = px(height);
    let display_width = f32::from(display.size.width);
    let display_height = f32::from(display.size.height);
    let x = f32::from(display.origin.x) + ((display_width - f32::from(width_px)) / 2.).max(0.);
    let y = f32::from(display.origin.y) + ((display_height - f32::from(height_px)) / 2.).max(0.);
    Bounds::new(point(gpui::px(x), gpui::px(y)), size(width_px, height_px))
}

/// Horizontally centre the window while keeping the popup's fixed top edge.
fn bounds_at_top(
    display: Bounds<gpui::Pixels>,
    width: f32,
    height: f32,
    top_offset: f32,
) -> Bounds<gpui::Pixels> {
    let width_px = px(width);
    let height_px = px(height);
    let display_width = f32::from(display.size.width);
    let x = f32::from(display.origin.x) + ((display_width - f32::from(width_px)) / 2.).max(0.);
    let y = f32::from(display.origin.y) + top_offset;
    Bounds::new(point(gpui::px(x), gpui::px(y)), size(width_px, height_px))
}

/// Filter action entries with the same nucleo fuzzy matcher as search,
/// preserving provider order.
fn filter_action_indices(actions: &[LauncherAction], query: &str) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() {
        return (0..actions.len()).collect();
    }
    let pattern = nucleo_matcher::pattern::Pattern::parse(
        query,
        nucleo_matcher::pattern::CaseMatching::Ignore,
        nucleo_matcher::pattern::Normalization::Smart,
    );
    let mut matcher = nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT);
    let mut buffer = Vec::new();
    actions
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            pattern
                .score(
                    nucleo_matcher::Utf32Str::new(&entry.action.title, &mut buffer),
                    &mut matcher,
                )
                .map(|_| index)
        })
        .collect()
}

fn text_width(text: &str, size: f32) -> f32 {
    text.chars().count() as f32 * size * 0.6
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HintAction {
    ToggleActions,
    TogglePreview,
    Confirm,
    Copy,
    Escape,
    OpenInApp,
    CloseAgent,
}

struct FooterHintSpec {
    label: String,
    keys: Vec<String>,
    action: Option<HintAction>,
    always: bool,
}

impl FooterHintSpec {
    fn new(label: &str, keys: &[&str], action: Option<HintAction>, always: bool) -> Self {
        Self {
            label: label.to_owned(),
            keys: keys
                .iter()
                .flat_map(|key| keycaps::keys_from_spec(key))
                .collect(),
            action,
            always,
        }
    }
}

fn footer_hint_width(label: &str, keys: &[String]) -> f32 {
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    text_width(label, 13.) + 8. + keycaps::keys_width(&key_refs)
}

fn footer_hint_group(label: &str, keys: &[&str], theme: &Theme) -> gpui::Div {
    div()
        .h(px(24.))
        .flex()
        .items_center()
        .gap(px(8.))
        .flex_shrink_0()
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(15.))
                .text_color(theme.foreground)
                .child(label.to_owned()),
        )
        .child(keycaps::keycaps(keys, theme.foreground, theme.muted))
}

fn hint_group_colored(
    label: &str,
    keys: &[&str],
    label_color: gpui::Hsla,
    key_color: gpui::Hsla,
    key_border: gpui::Hsla,
) -> gpui::Div {
    div()
        .h(px(24.))
        .flex()
        .items_center()
        .gap(px(8.))
        .flex_shrink_0()
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(15.))
                .text_color(label_color)
                .child(label.to_owned()),
        )
        .child(keycaps::keycaps(keys, key_color, key_border))
}

fn service_action_is_current(in_flight: Option<u64>, request: u64) -> bool {
    in_flight == Some(request)
}

/// The validated HTTP(S) destination a provider published for a row.
///
/// Service rows receive it as `webLink` domain data, which `ServiceBackend`
/// copies into the payload; embedded web rows carry the same URL there. Keying
/// on the link rather than on a provider id is what lets any provider publish a
/// page the frontend can render itself.
fn rex_terminal_from_item(item: &Item) -> Option<crate::rex::Terminal> {
    let value = item.payload.get("terminal")?;
    serde_json::from_value(value.clone()).ok()
}

fn web_link_url(item: &Item) -> Option<String> {
    let url = item
        .payload
        .get("url")
        .and_then(serde_json::Value::as_str)?;
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    Some(url.to_owned())
}

/// The URL the native panel renders when the row's primary action runs.
/// Secondary actions keep their own meaning, such as copying the URL.
fn web_search_url(item: &Item, primary: bool) -> Option<String> {
    primary.then(|| web_link_url(item)).flatten()
}

fn running_spinner_element(color: gpui::Hsla) -> gpui::AnyElement {
    if crate::macos::reduce_motion() {
        running_spinner(0., color).into_any_element()
    } else {
        running_spinner(0., color)
            .with_animation(
                "row-running-spinner",
                Animation::new(SPINNER_PERIOD).repeat(),
                move |_, delta| running_spinner(delta, color),
            )
            .into_any_element()
    }
}

/// One frame of the running-row spinner: a stroked circle with a quarter gap,
/// turned `delta` of a full revolution. GPUI's animation element drives the
/// repaints, so the loop owns no timer and stops with the row that draws it.
fn running_spinner(delta: f32, color: gpui::Hsla) -> gpui::Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = bounds.center();
            let half = f32::from(bounds.size.height).min(f32::from(bounds.size.width)) * 0.5;
            let radius = half - SPINNER_STROKE;
            if radius <= 0. {
                return;
            }
            let (cx, cy) = (f32::from(center.x), f32::from(center.y));
            let on_circle = |angle: f32| {
                Point::new(px(cx + radius * angle.cos()), px(cy + radius * angle.sin()))
            };
            // Three quarters of the ring: the gap is what makes a turning
            // circle read as a spinner rather than a hoop.
            let start = delta * std::f32::consts::TAU;
            let span = 0.75 * std::f32::consts::TAU;
            let mut path = PathBuilder::stroke(px(SPINNER_STROKE));
            path.move_to(on_circle(start));
            path.arc_to(
                Point::new(px(radius), px(radius)),
                px(0.),
                span > std::f32::consts::PI,
                true,
                on_circle(start + span),
            );
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(SPINNER_SIZE))
}

/// Piecewise-linear lookup across the three strip slots, clamped at the last.
/// A provider's own short glyph for an item, when it published one. Used where
/// a row has no image to draw and its name would be the wrong label.
fn icon_text(item: &Item) -> Option<String> {
    match &item.icon {
        Some(crate::core::IconDescriptor::Text(text)) if !text.starts_with("image://") => {
            let text = text.trim();
            (!text.is_empty() && text != "•").then(|| text.to_owned())
        }
        _ => None,
    }
}

fn filmstrip_slot(values: &[f32; 3], distance: f32) -> f32 {
    let last = values.len() - 1;
    if distance >= last as f32 {
        return values[last];
    }
    let index = distance.floor().max(0.) as usize;
    let fraction = distance - index as f32;
    values[index] + (values[index + 1] - values[index]) * fraction
}

#[allow(clippy::too_many_arguments)]
fn result_row(
    item: &Item,
    selected: bool,
    running: bool,
    theme: &Theme,
    image: Option<Arc<gpui::RenderImage>>,
    symbol_image: Option<Arc<gpui::RenderImage>>,
    show_icons: bool,
    meta: Option<String>,
    meta_column: Option<f32>,
    app_slot_empty: bool,
    agent_title_color: Option<gpui::Hsla>,
    agent_spinner_color: Option<gpui::Hsla>,
) -> gpui::Div {
    let title_color = agent_title_color.unwrap_or(if selected {
        theme.on_selection
    } else {
        theme.foreground
    });
    let meta_color = if selected {
        theme.on_selection
    } else {
        theme.muted
    };
    let mut row = div()
        .debug_selector(|| format!("suggestion-{}", item.id.0))
        .relative()
        .w_full()
        .min_w_0()
        .h_full()
        .rounded(px(ROW_RADIUS))
        .flex()
        .items_center()
        .gap(px(TITLE_X - ICON_X - ICON))
        .pl(px(if show_icons {
            ICON_X - ROW_X
        } else {
            TEXT_ONLY_X - ROW_X
        }))
        .pr(px(8.))
        .text_color(title_color)
        .bg(if selected {
            theme.selection
        } else {
            gpui::transparent_black()
        });
    if selected && theme.selection_needs_bar() {
        row = row.child(
            div()
                .debug_selector(|| format!("selection-accent-{}", item.id.0))
                .absolute()
                .left(px(0.))
                .top(px(12.))
                .bottom(px(12.))
                .w(px(2.))
                .rounded_full()
                .bg(theme.accent),
        );
    }
    if show_icons {
        let mut slot = div()
            .debug_selector(|| format!("suggestion-icon-{}", item.id.0))
            .size(px(ICON))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center();
        if let Some(image) = image {
            slot = slot.child(
                gpui::img(image)
                    .size(px(ICON))
                    .object_fit(gpui::ObjectFit::Contain),
            );
        } else if app_slot_empty {
            // Keep the 25.5 pt slot empty while the native icon loads.
        } else if let Some(symbol_image) = symbol_image {
            slot = slot.child(
                gpui::img(symbol_image)
                    .size(px(17.85))
                    .object_fit(gpui::ObjectFit::Contain),
            );
        } else if let Some(glyph) = row_meta::fallback_glyph(item) {
            slot = slot.child(
                div()
                    .text_size(px(19.))
                    .line_height(px(19.))
                    .text_color(theme.symbol)
                    .child(glyph),
            );
        }
        row = row.child(slot);
    }
    if running {
        let spin_color = agent_spinner_color.unwrap_or(theme.muted);
        row = row.child(
            div()
                .debug_selector(|| format!("suggestion-running-{}", item.id.0))
                .w(px(SPINNER_SIZE))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(running_spinner_element(spin_color)),
        );
    }
    row = row.child(
        div()
            .debug_selector(|| format!("suggestion-title-{}", item.id.0))
            .flex_1()
            .min_w_0()
            .text_size(px(16.))
            .line_height(px(19.))
            .truncate()
            .child(item.title.clone()),
    );
    if let (Some(meta), Some(width)) = (meta, meta_column) {
        row = row.child(
            div()
                .debug_selector(|| format!("suggestion-type-{}", item.id.0))
                .w(px(width))
                .flex_shrink_0()
                .text_size(px(13.))
                .line_height(px(15.))
                .text_color(meta_color)
                .truncate()
                .child(meta),
        );
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        HistoryStore, ItemId, Provider, ProviderId, ProviderRegistry, SearchContext, SearchQuery,
    };
    use crate::macos::{Application, ApplicationIconPixels, Platform};
    use crate::service::{IconResolver, application_service};
    use gpui::{
        AvailableSpace, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, point,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn prewarming_waits_for_a_selected_linked_result_and_respects_both_opt_outs() {
        let item = |provider: &str| Item {
            id: ItemId(format!("{provider}:one")),
            provider: ProviderId(provider.into()),
            title: "Result".into(),
            subtitle: None,
            keywords: Vec::new(),
            icon: None,
            score: 0.0,
            payload: serde_json::Value::Null,
        };
        let linked = |provider: &str| Item {
            payload: serde_json::json!({"url": "https://example.com"}),
            ..item(provider)
        };
        let options = WebPreviewOptions::default();
        // Nothing selected, or a row with no page to render: WebKit stays unloaded.
        assert!(!options.should_prewarm(None));
        assert!(!options.should_prewarm(Some(&item("apps"))));
        assert!(!options.should_prewarm(Some(&item("files"))));
        assert!(options.should_prewarm(Some(&linked("web"))));
        // The panel follows the published link, not the provider's name.
        assert!(options.should_prewarm(Some(&linked("docs"))));

        let cold = WebPreviewOptions {
            prewarm: false,
            ..options.clone()
        };
        assert!(!cold.should_prewarm(Some(&linked("web"))));
        // Opening results in the browser makes a warm panel pure waste.
        let external = WebPreviewOptions {
            inline: false,
            ..options
        };
        assert!(!external.should_prewarm(Some(&linked("web"))));
    }

    #[test]
    fn web_search_url_follows_the_published_link_and_the_primary_action() {
        let item = |provider: &str, url: serde_json::Value| Item {
            id: ItemId("web:google".into()),
            provider: ProviderId(provider.into()),
            title: "Search with Google".into(),
            subtitle: Some("Web".into()),
            keywords: Vec::new(),
            icon: None,
            score: 0.0,
            payload: serde_json::json!({"url": url}),
        };
        assert_eq!(
            web_search_url(
                &item(
                    "web",
                    serde_json::json!("https://www.google.com/search?q=rust")
                ),
                true
            )
            .as_deref(),
            Some("https://www.google.com/search?q=rust")
        );
        // Any provider publishing a validated link gets the same panel; only
        // the row's primary action opens it.
        assert_eq!(
            web_search_url(
                &item("docs", serde_json::json!("https://example.com")),
                true
            )
            .as_deref(),
            Some("https://example.com")
        );
        assert!(
            web_search_url(
                &item("web", serde_json::json!("https://example.com")),
                false
            )
            .is_none()
        );
        assert!(
            web_search_url(&item("web", serde_json::json!("file:///etc/passwd")), true).is_none()
        );
        assert!(
            web_search_url(&item("web", serde_json::json!("javascript:alert(1)")), true).is_none()
        );
    }

    struct FixtureService {
        dir: tempfile::TempDir,
        stop: Arc<std::sync::atomic::AtomicBool>,
        worker: Option<std::thread::JoinHandle<anyhow::Result<()>>>,
    }
    impl FixtureService {
        fn start() -> Self {
            Self::with_service(crate::service::Service::fixture().unwrap())
        }

        fn with_service(service: Arc<crate::service::Service>) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::Builder::new()
                .prefix("maccer-gpui-")
                .tempdir_in("/tmp")
                .unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            let server = crate::service::Server::bind(dir.path().join("rpc"), service).unwrap();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let worker_stop = stop.clone();
            let worker = std::thread::spawn(move || server.serve_until(&worker_stop));
            Self {
                dir,
                stop,
                worker: Some(worker),
            }
        }
        fn socket(&self) -> PathBuf {
            self.dir.path().join("rpc")
        }
    }
    impl Drop for FixtureService {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(worker) = self.worker.take() {
                worker.join().unwrap().unwrap();
            }
        }
    }

    fn test_window(cx: &TestAppContext, registry: ProviderRegistry) -> WindowHandle<Launcher> {
        let history = Arc::new(HistoryStore::in_memory().unwrap());
        let coordinator = Arc::new(SearchCoordinator::new(
            Arc::new(registry),
            history.clone(),
            50,
        ));
        let window = cx.update(|cx| {
            open_launcher(
                coordinator,
                history,
                LauncherOptions {
                    width: 680.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        // gpui's test platform does not implement `Platform::hide`. Turn off
        // the window-platform call so tests can exercise the hide path.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| launcher.hide_window = false)
                .unwrap()
        });
        window
    }

    #[gpui::test]
    fn backend_shortcut_opens_hidden_service_frontend_without_toggling(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt;
        let service = crate::service::Service::fixture().unwrap();
        let server = FixtureService::with_service(service.clone());
        let executable = server.dir.path().join("owned-frontend");
        std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let router = crate::service::FrontendRouter::new(
            crate::protocol::FrontendKind::Gpui,
            executable,
            server.socket(),
        )
        .unwrap();
        service.attach_frontend(router.clone()).unwrap();
        let window = open_service(cx, &server.socket());
        assert!(cx.read(|cx| window.read(cx).unwrap().state.screen.is_none()));
        router.present().unwrap();
        poll_service_until(
            cx,
            &window,
            "backend presentation while hidden",
            |launcher| launcher.state.screen == Some(Screen::Search) && !launcher.state.searching,
        );
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.replace_query("Catppuccin".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "explicit query", |launcher| {
            !launcher.state.searching
        });
        router.present().unwrap();
        // Give the independent presentation connection time to deliver again.
        for _ in 0..40 {
            pump_service(cx, &window);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(launcher.state.screen, Some(Screen::Search));
            assert_eq!(launcher.state.query, "Catppuccin");
            assert!(launcher.coordinator.is_none());
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| launcher.hide(cx))
                .unwrap()
        });
        router.present().unwrap();
        poll_service_until(
            cx,
            &window,
            "backend presentation after cancel",
            |launcher| launcher.state.screen == Some(Screen::Search),
        );
    }

    #[gpui::test]
    fn shared_web_and_clipboard_work_through_gpui_without_embedded_providers(
        cx: &mut TestAppContext,
    ) {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Desktop(Mutex<Vec<String>>);
        impl crate::macos::Platform for Desktop {
            fn launch_application(&self, _: &std::path::Path) -> Result<()> {
                unreachable!()
            }
            fn reveal_in_finder(&self, _: &std::path::Path) -> Result<()> {
                unreachable!()
            }
            fn open_url(&self, url: &str) -> Result<()> {
                self.0.lock().unwrap().push(format!("open:{url}"));
                Ok(())
            }
            fn copy_text(&self, text: &str) -> Result<()> {
                self.0.lock().unwrap().push(format!("copy:{text}"));
                Ok(())
            }
        }
        let desktop = Arc::new(Desktop::default());
        let clipboard = Arc::new(crate::providers::clipboard::ClipboardProvider::new(
            desktop.clone(),
            20,
        ));
        clipboard.capture(1, None);
        clipboard.capture(2, Some("Owned clipboard sample\nPreview body"));
        let web = crate::providers::web::WebProvider::new(
            desktop.clone(),
            crate::providers::web::WebProvider::default_engines(),
            "google".into(),
        )
        .unwrap();
        let service = crate::service::Service::new(
            vec![
                (
                    Arc::new(crate::service::WebServiceProvider::new(web)),
                    crate::core::ProviderConfig {
                        prefix: Some("?".into()),
                        ..Default::default()
                    },
                ),
                (
                    Arc::new(crate::service::ClipboardServiceProvider::new(clipboard)),
                    crate::core::ProviderConfig {
                        prefix: Some(":".into()),
                        ..Default::default()
                    },
                ),
            ],
            Arc::new(HistoryStore::in_memory().unwrap()),
        )
        .unwrap();
        let server = FixtureService::with_service(service);
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.show(window, cx);
                    launcher.replace_query("café & tea".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "Google result", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.title == "Search with Google")
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    assert!(launcher.coordinator.is_none());
                    assert!(
                        !launcher
                            .state
                            .items
                            .iter()
                            .any(|item| item.provider.0 == "clipboard")
                    );
                    launcher.on_confirm(&Confirm, window, cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "web action closes", |launcher| {
            launcher.state.screen.is_none()
        });
        assert_eq!(
            *desktop.0.lock().unwrap(),
            ["open:https://www.google.com/search?q=caf%C3%A9+%26+tea"]
        );
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.show(window, cx);
                    launcher.replace_query(":".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "scoped clipboard result", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.provider.0 == "clipboard")
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    assert!(
                        !launcher
                            .actions
                            .iter()
                            .any(|entry| entry.action.id.0 == "paste")
                    );
                    launcher.refresh_preview(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "clipboard text preview", |launcher| {
            launcher
                .service
                .as_ref()
                .and_then(|service| service.preview.as_ref())
                .is_some()
        });
        cx.update(|cx| window.update(cx, |launcher, _, cx| {
            let preview = launcher.service.as_ref().unwrap().preview.as_ref().unwrap();
            assert!(preview.blocks.iter().any(|block| matches!(block, crate::ui::service_preview::ServicePreviewBlock::Text { text, .. } if text.contains("Preview body"))));
            let item = launcher.state.items[0].clone();
            let pin = launcher
                .actions
                .iter()
                .find(|entry| entry.action.id.0 == "pin")
                .unwrap()
                .action
                .clone();
            launcher.activate(item, pin, cx);
        }).unwrap());
        poll_service_until(
            cx,
            &window,
            "pin refresh stays in clipboard prefix",
            |launcher| {
                !launcher.state.searching
                    && launcher.activation_in_flight.is_none()
                    && launcher
                        .state
                        .items
                        .iter()
                        .any(|item| item.subtitle.as_deref() == Some("Pinned"))
            },
        );
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    assert_eq!(launcher.state.query, ":");
                    launcher.on_confirm(&Confirm, window, cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "clipboard copy closes", |launcher| {
            launcher.state.screen.is_none()
        });
        assert_eq!(
            desktop.0.lock().unwrap().last().unwrap(),
            "copy:Owned clipboard sample\nPreview body"
        );
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn shared_clipboard_image_renders_a_preview_asset_in_gpui(cx: &mut TestAppContext) {
        struct Desktop;
        impl crate::macos::Platform for Desktop {
            fn launch_application(&self, _: &std::path::Path) -> Result<()> {
                unreachable!()
            }
            fn reveal_in_finder(&self, _: &std::path::Path) -> Result<()> {
                unreachable!()
            }
            fn open_url(&self, _: &str) -> Result<()> {
                unreachable!()
            }
            fn copy_text(&self, _: &str) -> Result<()> {
                Ok(())
            }
        }
        let clipboard = Arc::new(crate::providers::clipboard::ClipboardProvider::new(
            Arc::new(Desktop),
            20,
        ));
        clipboard.capture(1, None);
        let bytes = include_bytes!("../../tests/fixtures/orientation-alpha.png");
        let image = crate::macos::clipboard::ClipboardImage::from_bytes(
            crate::macos::clipboard::ClipboardImageFormat::Png,
            bytes,
        )
        .unwrap();
        assert!(
            clipboard.capture_snapshot(crate::macos::clipboard::ClipboardSnapshot {
                change_count: 2,
                content: Some(crate::macos::clipboard::ClipboardContent::Image(image)),
            })
        );
        // Warm the provider preview on the test thread. The GPUI test harness
        // occupies the main runloop that ImageIO's first-call setup may wait
        // on, while a real service keeps its Cocoa runloop pumping. This test
        // still exercises the service asset protocol, client fetch and GPUI
        // preview-cache handoff below.
        let rows = clipboard
            .search(
                &crate::core::SearchQuery {
                    raw: ":".into(),
                    text: String::new(),
                },
                &crate::core::SearchContext {
                    generation: 1,
                    cancellation: crate::core::CancellationToken::default(),
                    limit: 8,
                },
            )
            .unwrap();
        assert!(
            clipboard
                .preview(&rows[0], &crate::core::CancellationToken::default())
                .unwrap()
                .is_some()
        );
        let assets = crate::service::AssetStore::new(Arc::new(crate::service::NativeIconResolver));
        let service = crate::service::Service::with_assets(
            vec![(
                Arc::new(crate::service::ClipboardServiceProvider::with_assets(
                    clipboard,
                    assets.clone(),
                )),
                crate::core::ProviderConfig {
                    prefix: Some(":".into()),
                    ..Default::default()
                },
            )],
            Arc::new(HistoryStore::in_memory().unwrap()),
            assets,
        )
        .unwrap();
        let server = FixtureService::with_service(service);
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.show(window, cx);
                    launcher.replace_query(":".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "scoped clipboard image", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.provider.0 == "clipboard" && item.title == "PNG Image")
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| launcher.refresh_preview(cx))
                .unwrap()
        });
        poll_service_until(cx, &window, "service image preview asset", |launcher| {
            launcher
                .service
                .as_ref()
                .is_some_and(|service| service.preview.is_some())
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            let preview = launcher.service.as_ref().unwrap().preview.as_ref().unwrap();
            let crate::ui::service_preview::ServicePreviewBlock::Image {
                source: Some(source),
                alt,
                ..
            } = &preview.blocks[0]
            else {
                panic!("expected image preview block: {:?}", preview.blocks);
            };
            assert!(source.starts_with("image://maccer-previews/"));
            assert_eq!(alt, "PNG image · 2 × 2");
            let image = launcher
                .preview_cache
                .get(&PathBuf::from(source))
                .expect("preview asset pixels were prepared for GPUI");
            assert_eq!(image.frame_count(), 1);
            assert_eq!(
                image.as_bytes(0).unwrap(),
                &[0, 0, 255, 255, 0, 255, 0, 128, 255, 0, 0, 255, 0, 0, 0, 0]
            );
        });
    }

    #[gpui::test]
    fn typing_keeps_service_visuals_but_revokes_old_action_and_detail_authority(
        cx: &mut TestAppContext,
    ) {
        let server = FixtureService::start();
        let window = open_service(cx, &server.socket());
        cx.update(|cx| window.update(cx, |launcher, _, cx| {
            launcher.state.screen = Some(Screen::Search);
            let source = "image://maccer-icons/retained";
            let event = serde_json::json!({"request":1,"route":{"type":"home"},"items":[{
                "id":"old","provider":"clipboard","title":"Old result","iconSource":source,
                "detailsAvailable":true,"actions":[{"id":"copy","title":"Copy"}]
            }]});
            let service = launcher.service.as_mut().unwrap();
            let (_, items) = service.apply_results(&event).unwrap();
            launcher.state.generation = 1;
            launcher.state.apply_results(1, items);
            service.preview = Some(crate::ui::service_preview::ServicePreview::from_event("clipboard".into(), "old".into(), &[serde_json::json!({"type":"text","text":"Old preview","fallbackText":"Old preview"})]));
            launcher.preview_key = Some(("clipboard".into(), "old".into(), 1));
            let image = crate::ui::preview_image::PreparedPreview::new(Preview::Pixels { bgra: vec![1,2,3,255], width:1, height:1 }).unwrap().image.unwrap();
            launcher.cache_service_icon(PathBuf::from(source), image);
            let width = launcher.effective_width();
            let old_item = launcher.state.items[0].clone();
            launcher.replace_query("new query".into(), cx);
            launcher.start_search(cx);
            launcher.refresh_preview(cx);
            assert!(launcher.state.searching);
            assert_eq!(launcher.state.items[0].id.0, "old");
            assert_eq!(launcher.effective_width(), width, "pending search must not collapse the preview panel");
            assert!(launcher.icon_cache.contains_key(&PathBuf::from(source)), "typing must not evict displayed icons");
            let service = launcher.service.as_mut().unwrap();
            assert_eq!(service.icon_sources.get(&("clipboard".into(), "old".into())).map(String::as_str), Some(source));
            assert!(service.preview.is_some());
            assert!(service.authorized_actions.is_empty());
            assert!(service.search_request.is_none());
            assert!(service.detail_selection.is_none());
            assert!(service.details_available.is_empty());
            assert!(service
                .activate(
                    &old_item,
                    &Action { id: ActionId("copy".into()), title: "Copy".into() },
                    Default::default(),
                )
                .is_err());
            assert!(service.apply_details(&serde_json::json!({"request":1,"detailRequest":1,"provider":"clipboard","id":"old","content":[]})).is_none());
            // When a replacement is delivered, old preview content must go away.
            let request = launcher.state.generation;
            let (_, items) = service.apply_results(&serde_json::json!({"request":request,"route":{"type":"home"},"items":[]})).unwrap();
            launcher.state.apply_results(request, items);
            launcher.refresh_preview(cx);
            assert!(!launcher.has_preview());
            assert!(launcher.service.as_ref().unwrap().preview.is_none());
        }).unwrap());
    }

    #[gpui::test]
    fn service_details_palette_and_expiry_refresh_keep_fresh_authority(cx: &mut TestAppContext) {
        let server = FixtureService::start();
        let window = cx.update(|cx| {
            open_service_launcher(
                &server.socket(),
                LauncherOptions {
                    width: 480.,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.hide_window = false;
                    launcher.show(window, cx);
                    launcher.replace_query("Catppuccin".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        let wait = |cx: &mut TestAppContext, details: bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                cx.update(|cx| {
                    window
                        .update(cx, |launcher, _, cx| {
                            launcher.poll_service(cx);
                            if details {
                                launcher.refresh_preview(cx);
                            }
                        })
                        .unwrap()
                });
                if cx.read(|cx| {
                    let launcher = window.read(cx).unwrap();
                    !launcher.state.searching
                        && (!details || launcher.service.as_ref().unwrap().preview.is_some())
                }) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "service details timeout"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        wait(cx, false);
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.provider.0 == "themes")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                })
                .unwrap()
        });
        wait(cx, true);
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            let preview = launcher.service.as_ref().unwrap().preview.as_ref().unwrap();
            assert_eq!(preview.provider, "themes");
            assert!(preview.blocks.iter().any(|block| matches!(block, crate::ui::service_preview::ServicePreviewBlock::Palette { colors, .. } if !colors.is_empty())));
            assert!(!launcher.service.as_ref().unwrap().authorized_actions.is_empty());
        });
        let old = cx.read(|cx| window.read(cx).unwrap().state.generation);
        cx.update(|cx| window.update(cx, |launcher, _, cx| {
            launcher.clear_preview(cx);
            let service = launcher.service.as_mut().unwrap();
            let (next, sent) = service.refresh(old);
            sent.unwrap();
            launcher.state.generation = next;
            launcher.state.searching = true;
            assert!(service.authorized_actions.is_empty());
            assert!(service.apply_details(&serde_json::json!({"request":old,"detailRequest":service.details_request,"provider":"themes","id":"themes:fixture","content":[]})).is_none());
        }).unwrap());
        wait(cx, false);
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(launcher.state.generation > old);
            assert!(
                !launcher
                    .service
                    .as_ref()
                    .unwrap()
                    .authorized_actions
                    .is_empty()
            );
        });
    }

    #[gpui::test]
    fn service_catalog_browse_renders_read_only_palette_details(cx: &mut TestAppContext) {
        // Two resolved catalog entries with colors distinct from the active theme.
        let mut dark = watched_palette("#010203", "#0d0e0f", "#101112");
        dark.slug = "night-blue".into();
        dark.name = "Night Blue".into();
        let preview_dark = dark.clone();
        let mut light = watched_palette("#fafafa", "#004488", "#dddddd");
        light.slug = "day-white".into();
        light.name = "Day White".into();
        light.variant = "light".into();
        let catalog = crate::service::ThemeCatalog::from_palettes(vec![dark, light]).unwrap();
        let active = crate::service::ThemerState::fixture();
        let active_before = active.snapshot();
        let server = catalog_service(catalog, active.clone());
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| launcher.show(window, cx))
                .unwrap()
        });

        // The home view lists the Themes provider entry next to any results.
        poll_service_until(cx, &window, "home menu", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "themes")
        });

        // Activating the entry navigates to the read-only provider route.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.id.0 == "themes")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "theme provider scope", |launcher| {
            !launcher.state.searching
                && launcher.service.as_ref().is_some_and(|s| s.provider_scope)
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "themes:night-blue")
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "themes:day-white")
        });

        // Selecting a theme requests lazy details through the generic preview path.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.id.0 == "themes:night-blue")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    assert!(
                        launcher.actions.is_empty(),
                        "read-only themes expose no actions"
                    );
                    launcher.refresh_preview(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "theme palette details", |launcher| {
            launcher
                .service
                .as_ref()
                .and_then(|service| service.preview.as_ref())
                .is_some()
        });
        let theme_before = cx.read(|cx| window.read(cx).unwrap().theme.clone());
        assert_ne!(
            theme_before,
            Theme::from_palette(&preview_dark),
            "the active window theme is not the previewed palette"
        );
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            let service = launcher.service.as_ref().unwrap();
            let preview = service.preview.as_ref().unwrap();
            assert_eq!(preview.provider, "themes");
            assert_eq!(preview.id, "themes:night-blue");
            let swatches: Vec<_> = preview
                .blocks
                .iter()
                .filter_map(|block| match block {
                    crate::ui::service_preview::ServicePreviewBlock::Palette { colors, .. } => {
                        Some(colors)
                    }
                    _ => None,
                })
                .collect();
            assert!(!swatches.is_empty(), "resolved palette blocks render");
            assert!(
                swatches.iter().all(|colors| colors.len() <= 16),
                "each palette block stays within the adapter bound"
            );
            assert!(preview.blocks.iter().any(|block| matches!(
                block,
                crate::ui::service_preview::ServicePreviewBlock::Metadata { .. }
            )));
            assert!(
                service.authorized_actions.values().all(Vec::is_empty),
                "theme results authorize no actions"
            );
        });

        // Return on a theme result neither applies a theme nor closes the window.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_confirm(&Confirm, window, cx)
                })
                .unwrap()
        });
        // Give any wrongly authorized action time to run before asserting.
        pump_for(cx, &window, 400);
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(launcher.theme, theme_before);
            assert!(launcher.activation_in_flight.is_none());
            assert_eq!(launcher.state.screen, Some(Screen::Search));
            assert!(
                launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "themes:night-blue"),
                "the confirmed view stays open"
            );
            assert!(launcher.service.as_ref().unwrap().preview.is_some());
        });
        // The shared active palette is unchanged by browsing and details.
        assert_eq!(active.snapshot(), active_before);
    }

    fn pump_for(cx: &mut TestAppContext, window: &WindowHandle<Launcher>, millis: u64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(millis);
        while std::time::Instant::now() < deadline {
            pump_service(cx, window);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[gpui::test]
    fn service_frontend_searches_fixture_and_cmd_p_returns_home(cx: &mut TestAppContext) {
        let server = FixtureService::start();
        let window = cx.update(|cx| {
            open_service_launcher(
                &server.socket(),
                LauncherOptions {
                    width: 680.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.hide_window = false;
                    launcher.show(window, cx);
                })
                .unwrap()
        });
        let wait_for_results = |cx: &mut TestAppContext, window: &WindowHandle<Launcher>| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                cx.update(|cx| {
                    window
                        .update(cx, |launcher, _, cx| launcher.poll_service(cx))
                        .unwrap()
                });
                if cx.read(|cx| {
                    let launcher = window.read(cx).unwrap();
                    !launcher.state.searching && launcher.activation_in_flight.is_none()
                }) {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "service result timeout"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        wait_for_results(cx, &window);
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(launcher.coordinator.is_none());
            assert!(launcher.history.is_none());
            assert!(launcher.state.items.iter().any(|item| item.id.0 == "apps"));
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.id.0 == "apps")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    window.focus(&launcher.search_input.read(cx).focus_handle(cx));
                })
                .unwrap()
        });
        wait_for_results(cx, &window);
        cx.read(|cx| {
            assert!(
                window
                    .read(cx)
                    .unwrap()
                    .service
                    .as_ref()
                    .unwrap()
                    .provider_scope
            )
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_provider_picker(&ProviderPicker, window, cx)
                })
                .unwrap()
        });
        wait_for_results(cx, &window);
        cx.read(|cx| {
            assert!(
                !window
                    .read(cx)
                    .unwrap()
                    .service
                    .as_ref()
                    .unwrap()
                    .provider_scope
            )
        });
    }

    /// A complete, schema-1 mac-themer palette with the requested colors, so a
    /// watched file always passes the service's strict validation.
    fn watched_palette(
        surface: &str,
        accent: &str,
        selection: &str,
    ) -> crate::protocol::ThemePalette {
        fn colors(
            keys: &[&str],
            base: &str,
            overrides: &[(&str, &str)],
        ) -> std::collections::BTreeMap<String, String> {
            keys.iter()
                .map(|key| {
                    let value = overrides
                        .iter()
                        .find(|(name, _)| name == key)
                        .map(|(_, value)| *value)
                        .unwrap_or(base);
                    ((*key).to_owned(), value.to_owned())
                })
                .collect()
        }
        crate::protocol::ThemePalette {
            schema: 1,
            slug: "watched".into(),
            name: "Watched".into(),
            variant: "dark".into(),
            alpha_byte: 200,
            palette: colors(
                &crate::protocol::THEME_PALETTE_KEYS,
                "#000000",
                &[
                    ("accent", accent),
                    ("selection_background", selection),
                    ("selection_foreground", "#ffffff"),
                ],
            ),
            tokens: colors(
                &crate::protocol::THEME_TOKEN_KEYS,
                "#111111",
                &[("surface", surface), ("outline_variant", "#222222")],
            ),
            border: colors(
                &crate::protocol::THEME_BORDER_KEYS,
                "#333333",
                &[("active", "#444444")],
            ),
            bar: colors(
                &crate::protocol::THEME_BAR_KEYS,
                "#555555",
                &[("label", "#aaaaaa"), ("muted", "#777777")],
            ),
        }
    }

    fn write_theme(dir: &std::path::Path, palette: &crate::protocol::ThemePalette) {
        std::fs::write(
            dir.join("current.json"),
            serde_json::to_vec(palette).unwrap(),
        )
        .unwrap();
    }

    /// A service whose only shared state is a watched mac-themer directory and
    /// which has no providers, so theme delivery cannot depend on a search.
    fn watched_service(dir: &std::path::Path) -> FixtureService {
        let service = crate::service::Service::with_state(
            vec![],
            Arc::new(HistoryStore::in_memory().unwrap()),
            None,
            crate::service::ThemerState::watch(dir.to_path_buf()),
        )
        .unwrap();
        FixtureService::with_service(service)
    }

    /// A service whose only provider is the read-only theme catalog, with an
    /// independent active palette so previewing a theme cannot be confused
    /// with applying one.
    fn catalog_service(
        catalog: Arc<crate::service::ThemeCatalog>,
        theme: Arc<crate::service::ThemerState>,
    ) -> FixtureService {
        catalog_service_with(catalog, theme, false)
    }

    /// The production shape of a theme scope: a card that can Apply and the two
    /// page commands behind it.
    fn catalog_service_with_apply(
        catalog: Arc<crate::service::ThemeCatalog>,
        theme: Arc<crate::service::ThemerState>,
        install: bool,
    ) -> FixtureService {
        let provider = crate::service::ThemeServiceProvider::with_apply(
            catalog,
            crate::service::ThemeApply::new(std::path::PathBuf::from("/nonexistent/mac-themer")),
        )
        .with_theme(theme.clone());
        let provider: crate::service::ThemeServiceProvider = if install {
            provider.with_install(crate::service::ThemeInstall::new(std::path::PathBuf::from(
                "/nonexistent/mac-themer",
            )))
        } else {
            provider
        };
        let service = crate::service::Service::with_state(
            vec![(
                Arc::new(provider),
                crate::core::ProviderConfig {
                    enabled: true,
                    max_results: 50,
                    ..Default::default()
                },
            )],
            Arc::new(HistoryStore::in_memory().unwrap()),
            None,
            theme.clone(),
        )
        .unwrap();
        FixtureService::with_service(service)
    }

    /// A themes scope that also publishes install and remove, so a strip of
    /// palette cards has to share its geometry with the page's commands.
    fn catalog_service_with(
        catalog: Arc<crate::service::ThemeCatalog>,
        theme: Arc<crate::service::ThemerState>,
        install: bool,
    ) -> FixtureService {
        let provider = crate::service::ThemeServiceProvider::new(catalog).with_theme(theme.clone());
        let provider: crate::service::ThemeServiceProvider = if install {
            provider.with_install(crate::service::ThemeInstall::new(std::path::PathBuf::from(
                "/nonexistent/mac-themer",
            )))
        } else {
            provider
        };
        let provider: Arc<dyn crate::service::ServiceProvider> = Arc::new(provider);
        let service = crate::service::Service::with_state(
            vec![(provider, crate::core::ProviderConfig::default())],
            Arc::new(HistoryStore::in_memory().unwrap()),
            None,
            theme,
        )
        .unwrap();
        FixtureService::with_service(service)
    }

    /// A provider whose only action carries a plain confirmation prompt, so the
    /// frontend can prove it stages consent before any invoke reaches the backend.
    struct ConfirmationProvider {
        activations: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Provider for ConfirmationProvider {
        fn id(&self) -> ProviderId {
            ProviderId("confirm".into())
        }
        fn name(&self) -> &str {
            "Confirm"
        }
        fn search(&self, _: &SearchQuery, _: &SearchContext) -> Result<Vec<Item>> {
            Ok(["one", "two"]
                .into_iter()
                .map(|suffix| Item {
                    id: ItemId(format!("confirm:{suffix}")),
                    provider: ProviderId("confirm".into()),
                    title: format!("Apply {suffix}"),
                    subtitle: None,
                    keywords: vec![],
                    icon: None,
                    score: 0.0,
                    payload: serde_json::Value::Null,
                })
                .collect())
        }
        fn actions(&self, _: &Item) -> Vec<Action> {
            vec![Action {
                id: ActionId("apply".into()),
                title: "Apply".into(),
            }]
        }
        fn activate(&self, _: &Item, _: &Action) -> Result<ActionOutcome> {
            self.activations
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ActionOutcome::KeepOpen("applied".into()))
        }
    }
    impl crate::service::ServiceProvider for ConfirmationProvider {
        fn description(&self) -> &str {
            "Confirmable demo provider"
        }
        fn kind(&self) -> &str {
            "confirm"
        }
        fn presentation(&self, _: &Item) -> crate::service::ItemPresentation {
            crate::service::ItemPresentation {
                kind: "confirm".into(),
                icon: None,
                content: vec![],
                data: None,
            }
        }
        fn action_confirmation(&self, _: &Item, _: &Action) -> Option<String> {
            Some("Apply thing? It changes shared state.".into())
        }
    }

    /// A browse provider whose `kind` is `wallpaper`, so the service publishes
    /// a filmstrip for its results.
    struct FilmstripProvider {
        activations: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Provider for FilmstripProvider {
        fn id(&self) -> ProviderId {
            ProviderId("walls".into())
        }
        fn name(&self) -> &str {
            "Walls"
        }
        fn search(&self, _: &SearchQuery, _: &SearchContext) -> Result<Vec<Item>> {
            Ok(["Wall A", "Wall B", "Wall C", "Wall D"]
                .into_iter()
                .enumerate()
                .map(|(index, title)| Item {
                    id: ItemId(format!("walls:{index}")),
                    provider: ProviderId("walls".into()),
                    title: title.into(),
                    subtitle: Some(format!("pack · {index}.webp")),
                    keywords: vec![],
                    icon: None,
                    score: -(index as f64),
                    payload: serde_json::Value::Null,
                })
                .collect())
        }
        fn actions(&self, _: &Item) -> Vec<Action> {
            vec![Action {
                id: ActionId("set".into()),
                title: "Set wallpaper".into(),
            }]
        }
        fn activate(&self, _: &Item, _: &Action) -> Result<ActionOutcome> {
            self.activations
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ActionOutcome::KeepOpen("Wallpaper set.".into()))
        }
    }
    impl crate::service::ServiceProvider for FilmstripProvider {
        fn description(&self) -> &str {
            "Browse every installed wallpaper."
        }
        fn kind(&self) -> &str {
            "wallpaper"
        }
        fn presentation(&self, item: &Item) -> crate::service::ItemPresentation {
            crate::service::ItemPresentation {
                kind: "wallpaper".into(),
                icon: Some(crate::protocol::Icon::Glyph {
                    name: "wallpaper".into(),
                    fallback_text: item.title.chars().next().unwrap_or('◧').to_string(),
                }),
                content: vec![],
                data: Some(crate::protocol::DomainData::WallpaperSummary {
                    schema_version: 1,
                    theme_slug: "pack".into(),
                    wallpaper_id: format!("{}.webp", item.title.replace(' ', "-").to_lowercase()),
                }),
            }
        }
    }

    fn filmstrip_service(activations: Arc<std::sync::atomic::AtomicUsize>) -> FixtureService {
        let provider: Arc<dyn crate::service::ServiceProvider> =
            Arc::new(FilmstripProvider { activations });
        let service = crate::service::Service::new(
            vec![(
                provider,
                crate::core::ProviderConfig {
                    // A picker is browsed by prefix, exactly like `/walls`.
                    prefix: Some("/walls".into()),
                    default_search: false,
                    ..Default::default()
                },
            )],
            Arc::new(HistoryStore::in_memory().unwrap()),
        )
        .unwrap();
        FixtureService::with_service(service)
    }

    /// A theme scope is the same strip at its own size, drawing palette cards:
    /// the theme's surface, its six accents, its name and a dot when the desktop
    /// is wearing it.
    #[gpui::test]
    fn the_provider_menu_is_a_list_of_names_only(cx: &mut TestAppContext) {
        let server = FixtureService::start();
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| launcher.show(window, cx))
                .unwrap()
        });
        poll_service_until(cx, &window, "home menu", |launcher| {
            !launcher.state.searching && !launcher.state.items.is_empty()
        });
        let first = cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(
                launcher
                    .state
                    .items
                    .iter()
                    .all(|item| item.provider.0 == "menu"),
                "the home view is the provider menu"
            );
            launcher.state.items[0].id.0.clone()
        });
        let view = window.root(cx).unwrap();
        let mut visual = VisualTestContext::from_window(*window, cx);
        let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        visual.simulate_resize(bounds.size);
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::Definite(bounds.size.height),
            ),
            |_, _| view.clone().into_any_element(),
        );
        // A provider symbol and one name: no subtitle, no meta column.
        let row = visual
            .debug_bounds(Box::leak(format!("suggestion-{first}").into_boxed_str()))
            .expect("the provider row is painted");
        let title = visual
            .debug_bounds(Box::leak(
                format!("suggestion-title-{first}").into_boxed_str(),
            ))
            .expect("the provider name is painted");
        let icon = visual
            .debug_bounds(Box::leak(
                format!("suggestion-icon-{first}").into_boxed_str(),
            ))
            .expect("the home row carries a symbol slot");
        assert!(
            (f32::from(icon.size.width) - f32::from(px(ICON))).abs() <= 1.
                && (f32::from(icon.size.height) - f32::from(px(ICON))).abs() <= 1.
        );
        assert!(
            (f32::from(title.left()) - (f32::from(row.left()) + f32::from(px(35.5)))).abs() < 1.,
            "the name starts after the 25.5 pt icon and 6 pt gap: {:?}",
            title
        );
        assert!(
            (f32::from(title.size.height) - f32::from(px(19.))).abs() < 1.,
            "one line, no subtitle: {:?}",
            title.size
        );
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("suggestion-type-{first}").into_boxed_str()
                ))
                .is_none(),
            "home rows have no meta column"
        );
    }

    #[gpui::test]
    fn reopening_service_home_paints_cached_menu_before_the_refresh(cx: &mut TestAppContext) {
        let server = FixtureService::start();
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| launcher.show(window, cx))
                .unwrap()
        });
        poll_service_until(cx, &window, "initial home menu", |launcher| {
            !launcher.state.searching
                && !launcher.state.items.is_empty()
                && launcher
                    .state
                    .items
                    .iter()
                    .all(|item| item.provider.0 == "menu")
        });
        let home_ids: Vec<_> = cx.read(|cx| {
            window
                .read(cx)
                .unwrap()
                .state
                .items
                .iter()
                .map(|item| item.id.0.clone())
                .collect()
        });

        // Enter a provider scope so reopening must not reuse that route.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.id.0 == "apps")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "provider scope", |launcher| {
            !launcher.state.searching
                && launcher
                    .service
                    .as_ref()
                    .is_some_and(|service| service.provider_scope)
        });

        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| launcher.hide(cx))
                .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| launcher.show(window, cx))
                .unwrap()
        });

        // The first frame after show must already be the home menu: no poll or
        // IPC result has been processed yet, and no loading state is visible.
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(launcher.state.screen == Some(Screen::Search));
            assert!(!launcher.state.searching);
            assert!(!launcher.state.items.is_empty());
            assert!(
                launcher
                    .state
                    .items
                    .iter()
                    .all(|item| item.provider.0 == "menu"),
                "reopening must paint the cached home menu, not provider rows"
            );
            assert_eq!(
                launcher
                    .state
                    .items
                    .iter()
                    .map(|item| item.id.0.clone())
                    .collect::<Vec<_>>(),
                home_ids
            );
        });
        let height = cx.update(|cx| {
            window
                .update(cx, |_, window, _| window.bounds().size.height)
                .unwrap()
        });
        assert!(
            height > px(120.),
            "the cached home menu must paint at its list height immediately, got {height:?}"
        );

        // The background home search replaces the cache without changing the
        // visible shape of the screen.
        poll_service_until(cx, &window, "refreshed home menu", |launcher| {
            !launcher.state.searching
                && !launcher.state.items.is_empty()
                && launcher
                    .state
                    .items
                    .iter()
                    .all(|item| item.provider.0 == "menu")
        });
    }

    #[gpui::test]
    fn a_theme_picker_paints_palette_cards_on_the_smaller_strip(cx: &mut TestAppContext) {
        let mut night = watched_palette("#010203", "#0d0e0f", "#101112");
        night.slug = "night-blue".into();
        night.name = "Night Blue".into();
        let catalog = crate::service::ThemeCatalog::from_palettes(vec![night]).unwrap();
        // The desktop already wears this one, so its card carries the marker.
        let active = crate::service::ThemerState::fixture_named("night-blue");
        let server = catalog_service(catalog, active);
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.options.width = 480.;
                    launcher.show(window, cx);
                    launcher.replace_query("night".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "theme cards", |launcher| {
            launcher.state.items.len() == 1
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(launcher.is_filmstrip(), "a theme scope is a filmstrip");
            assert!(
                launcher.is_palette_strip(),
                "every frame carries a palette card"
            );
            assert_eq!(launcher.effective_width(), THEME_STRIP.width());
            assert_eq!(THEME_STRIP.width(), 760.);
            assert_eq!(
                launcher.strip_geometry().window_height(),
                THEME_STRIP.window_height()
            );
            // 1 border + 50 header + 16 air + 176 frame + 16 air + 40 footer.
            assert_eq!(THEME_STRIP.window_height(), 298.);
        });

        let view = window.root(cx).unwrap();
        let mut visual = VisualTestContext::from_window(*window, cx);
        let width = THEME_STRIP.width();
        let height = THEME_STRIP.window_height();
        visual.simulate_resize(size(px(width), px(height)));
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(width)),
                AvailableSpace::Definite(px(height)),
            ),
            |_, _| view.clone().into_any_element(),
        );
        let focused = visual
            .debug_bounds("filmstrip-tile-0")
            .expect("the palette card is painted");
        assert!(
            (f32::from(focused.size.width) - f32::from(px(248.))).abs() < 1.,
            "the focused card is 248 reference wide: {:?}",
            focused.size
        );
        assert!(
            (f32::from(focused.size.height) - f32::from(px(176.))).abs() < 1.,
            "the focused card is 176 reference tall: {:?}",
            focused.size
        );
        // 1 border + 50 header + 16 of air: the card never touches the rule.
        assert!(
            (f32::from(focused.origin.y) - f32::from(px(66.))).abs() < 1.,
            "the card sits 16 below the bar rule: {:?}",
            focused.origin
        );
        assert!(
            visual.debug_bounds("filmstrip-live-0").is_some(),
            "the applied theme is marked"
        );
    }

    #[gpui::test]
    fn a_wallpaper_picker_paints_a_filmstrip_and_steps_between_tiles(cx: &mut TestAppContext) {
        let activations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server = filmstrip_service(activations.clone());
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.options.width = 480.;
                    launcher.show(window, cx);
                    launcher.replace_query("/walls".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        let opened = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        poll_service_until(cx, &window, "wallpaper tiles", |launcher| {
            launcher.state.items.len() == 4
        });
        let filmstrip_bounds =
            cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        let display = cx.update(|cx| {
            window
                .update(cx, |_, window, _| {
                    window.pointer_display().unwrap().bounds()
                })
                .unwrap()
        });
        assert_eq!(
            filmstrip_bounds.origin.y, opened.origin.y,
            "switching from the list to the filmstrip keeps the fixed top"
        );
        assert_eq!(filmstrip_bounds.center().x, display.center().x);
        assert!(
            (filmstrip_bounds.size.height - px(WALLPAPER_STRIP.window_height())).abs() <= px(1.)
        );
        // The provider owns the body shape, and the strip is wider than a list.
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(launcher.is_filmstrip(), "a wallpaper scope is a filmstrip");
            assert_eq!(launcher.effective_width(), WALLPAPER_STRIP.width());
            assert_eq!(
                launcher.service.as_ref().unwrap().layout,
                crate::ui::service_backend::ServiceLayout::Filmstrip
            );
            assert_eq!(
                selected_result_index(&launcher.state.items, &launcher.state.selection),
                Some(0)
            );
        });

        let body = |cx: &mut TestAppContext| {
            let view = window.root(cx).unwrap();
            let mut visual = VisualTestContext::from_window(*window, cx);
            let height = WALLPAPER_STRIP.window_height();
            visual.simulate_resize(size(px(WALLPAPER_STRIP.width()), px(height)));
            visual.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(px(WALLPAPER_STRIP.width())),
                    AvailableSpace::Definite(px(height)),
                ),
                |_, _| view.clone().into_any_element(),
            );
            visual
        };
        let mut visual = body(cx);
        assert!(
            visual.debug_bounds("filmstrip").is_some(),
            "the strip is painted"
        );
        assert!(
            visual.debug_bounds("filmstrip-tile-0").is_some(),
            "the focused tile is painted"
        );
        assert!(
            visual.debug_bounds("filmstrip-tile-1").is_some(),
            "its neighbour is painted"
        );
        let focused = visual.debug_bounds("filmstrip-tile-0").unwrap();
        let neighbour = visual.debug_bounds("filmstrip-tile-1").unwrap();
        assert!(
            focused.size.width > neighbour.size.width,
            "the focused frame is the largest: {:?} vs {:?}",
            focused.size,
            neighbour.size
        );
        // The strip wraps: the last wallpaper sits to the left of the first,
        // so a five-frame window is always full.
        assert!(
            visual.debug_bounds("filmstrip-tile-2").is_some(),
            "the second frame to the right is painted"
        );
        assert!(
            visual.debug_bounds("filmstrip-tile-3").is_some(),
            "the strip rotates: the last wallpaper is already on the left"
        );
        // The frames butt-join: the neighbour starts exactly where the focused
        // frame ends, which is what makes the row read as one continuous strip.
        let gap: f32 = (neighbour.origin.x - (focused.origin.x + focused.size.width)).into();
        assert!(gap.abs() < 1., "frames are continuous, gap was {gap}");

        // Stepping right moves the selection; the chase settles on it.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_move_down(&MoveDown, window, cx)
                })
                .unwrap()
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(
                selected_result_index(&launcher.state.items, &launcher.state.selection),
                Some(1)
            );
        });
        for _ in 0..90 {
            pump_service(cx, &window);
        }
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(
                (launcher.filmstrip_pos - 1.).abs() < 0.05,
                "the strip settles on the selection, got {}",
                launcher.filmstrip_pos
            );
        });
        // Plain arrows belong to the strip, not to the caret, while it shows.
        let mut visual = body(cx);
        visual.simulate_keystrokes("right");
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(
                selected_result_index(&launcher.state.items, &launcher.state.selection),
                Some(2),
                "the right arrow steps the strip"
            );
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_move_up(&MoveUp, window, cx)
                })
                .unwrap()
        });

        // Stepping past the last frame wraps to the first and keeps the strip
        // travelling forward: an endless rotation, never a rewind.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    for _ in 0..3 {
                        launcher.on_move_down(&MoveDown, window, cx);
                    }
                })
                .unwrap()
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(
                selected_result_index(&launcher.state.items, &launcher.state.selection),
                Some(0),
                "the last frame wraps to the first"
            );
        });
        for _ in 0..140 {
            pump_service(cx, &window);
        }
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(
                launcher.filmstrip_pos > 3.9,
                "the strip rotated forward past the end, got {}",
                launcher.filmstrip_pos
            );
        });
        // And the other way: from the first frame, left lands on the last one.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_move_up(&MoveUp, window, cx)
                })
                .unwrap()
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(
                selected_result_index(&launcher.state.items, &launcher.state.selection),
                Some(3)
            );
        });

        // Enter runs the wallpaper action, not a row confirmation.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_confirm(&Confirm, window, cx)
                })
                .unwrap()
        });
        pump_for(cx, &window, 300);
        assert_eq!(
            activations.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "confirming a tile sets that wallpaper exactly once"
        );
    }

    fn confirmation_service(activations: Arc<std::sync::atomic::AtomicUsize>) -> FixtureService {
        let provider: Arc<dyn crate::service::ServiceProvider> =
            Arc::new(ConfirmationProvider { activations });
        let service = crate::service::Service::new(
            vec![(provider, crate::core::ProviderConfig::default())],
            Arc::new(HistoryStore::in_memory().unwrap()),
        )
        .unwrap();
        FixtureService::with_service(service)
    }

    fn open_service(cx: &mut TestAppContext, socket: &std::path::Path) -> WindowHandle<Launcher> {
        let window = cx.update(|cx| {
            open_service_launcher(
                socket,
                LauncherOptions {
                    width: 480.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        // gpui's test platform does not implement `Platform::hide`.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| launcher.hide_window = false)
                .unwrap()
        });
        window
    }

    fn pump_service(cx: &mut TestAppContext, window: &WindowHandle<Launcher>) {
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.poll_service_window(window, cx)
                })
                .unwrap()
        });
    }

    fn poll_service_until(
        cx: &mut TestAppContext,
        window: &WindowHandle<Launcher>,
        what: &str,
        mut done: impl FnMut(&Launcher) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            pump_service(cx, window);
            if cx.read(|cx| done(window.read(cx).unwrap())) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn open_confirmable(
        cx: &mut TestAppContext,
        server: &FixtureService,
    ) -> WindowHandle<Launcher> {
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.show(window, cx);
                    launcher.replace_query("apply".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "confirmable result", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "confirm:one")
        });
        window
    }

    fn select_confirmable(launcher: &mut Launcher, cx: &mut Context<Launcher>) {
        let item = launcher
            .state
            .items
            .iter()
            .find(|item| item.id.0 == "confirm:one")
            .unwrap()
            .clone();
        launcher
            .state
            .selection
            .reconcile(std::slice::from_ref(&item));
        launcher.refresh_actions();
        launcher.activate(
            launcher.actions[0].item.clone(),
            launcher.actions[0].action.clone(),
            cx,
        );
    }

    #[gpui::test]
    fn service_action_confirmation_stages_then_sends_once(cx: &mut TestAppContext) {
        let activations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server = confirmation_service(activations.clone());
        let window = open_confirmable(cx, &server);

        // Selecting the action stages the prompt; nothing is sent to the backend.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    select_confirmable(launcher, cx);
                    let service = launcher.service.as_ref().unwrap();
                    assert!(service.pending_confirmation.is_some());
                    assert_eq!(
                        service.pending_confirmation.as_ref().unwrap().prompt,
                        "Apply thing? It changes shared state."
                    );
                    assert!(service.pending_action.is_none());
                    assert!(launcher.activation_in_flight.is_none());
                })
                .unwrap()
        });
        // The prompt is modal: navigation cannot move selection out from under it.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    let before = launcher
                        .state
                        .selection
                        .selected()
                        .map(|(p, i)| (p.to_owned(), i.to_owned()));
                    launcher.on_move_down(&MoveDown, window, cx);
                    assert_eq!(
                        launcher
                            .state
                            .selection
                            .selected()
                            .map(|(p, i)| (p.to_owned(), i.to_owned())),
                        before,
                        "selection is frozen while a confirmation is staged"
                    );
                    assert!(
                        launcher
                            .service
                            .as_ref()
                            .unwrap()
                            .pending_confirmation
                            .is_some()
                    );
                })
                .unwrap()
        });
        assert_eq!(
            activations.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no operation is sent before consent"
        );

        // Escape dismisses the prompt without sending anything.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_escape(&Escape, window, cx);
                    assert!(
                        launcher
                            .service
                            .as_ref()
                            .unwrap()
                            .pending_confirmation
                            .is_none()
                    );
                })
                .unwrap()
        });
        assert_eq!(activations.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Re-stage and confirm; exactly one invoke reaches the provider.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_confirmable(launcher, cx);
                    assert!(
                        launcher
                            .service
                            .as_ref()
                            .unwrap()
                            .pending_confirmation
                            .is_some()
                    );
                    launcher.on_confirm(&Confirm, window, cx);
                    assert!(
                        launcher
                            .service
                            .as_ref()
                            .unwrap()
                            .pending_confirmation
                            .is_none()
                    );
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "confirmed activation", |launcher| {
            activations.load(std::sync::atomic::Ordering::SeqCst) == 1
                && launcher.error.as_deref() == Some("applied")
        });
        assert_eq!(activations.load(std::sync::atomic::Ordering::SeqCst), 1);
        cx.read(|cx| {
            assert_eq!(window.read(cx).unwrap().error.as_deref(), Some("applied"));
        });
    }

    /// Values the option provider received, in the order it received them.
    type Recorded =
        Arc<std::sync::Mutex<Vec<(String, std::collections::BTreeMap<String, String>)>>>;

    /// A provider whose two rows are options: one asks for a text value, one
    /// asks which of two choices to run and then wants consent. Every word the
    /// frontend draws comes from here, so a test that passes proves the dialog
    /// is provider-driven rather than the launcher's own popup.
    struct OptionProvider {
        activated: Recorded,
    }
    impl Provider for OptionProvider {
        fn id(&self) -> ProviderId {
            ProviderId("options".into())
        }
        fn name(&self) -> &str {
            "Options"
        }
        fn search(&self, _: &SearchQuery, _: &SearchContext) -> Result<Vec<Item>> {
            Ok([("ins", "Install an option"), ("rem", "Remove an option")]
                .into_iter()
                .enumerate()
                .map(|(index, (suffix, title))| Item {
                    id: ItemId(format!("options:{suffix}")),
                    provider: ProviderId("options".into()),
                    title: title.into(),
                    subtitle: Some("option".into()),
                    keywords: vec![],
                    icon: None,
                    score: -(index as f64),
                    payload: serde_json::Value::Null,
                })
                .collect())
        }
        fn actions(&self, item: &Item) -> Vec<Action> {
            if item.id.0 == "options:new" {
                return vec![Action {
                    id: ActionId("add".into()),
                    title: "Add an option from a link".into(),
                }];
            }
            vec![Action {
                id: ActionId("run".into()),
                title: if item.id.0.ends_with("ins") {
                    "Install from GitHub".into()
                } else {
                    "Remove it".into()
                },
            }]
        }
        fn activate(&self, _: &Item, _: &Action) -> Result<ActionOutcome> {
            Ok(ActionOutcome::KeepOpen("activated without input".into()))
        }
        fn activate_with_input(
            &self,
            item: &Item,
            _: &Action,
            input: &std::collections::BTreeMap<String, String>,
        ) -> Result<ActionOutcome> {
            self.activated
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push((item.id.0.clone(), input.clone()));
            Ok(ActionOutcome::KeepOpen("done".into()))
        }
    }
    impl crate::service::ServiceProvider for OptionProvider {
        fn scope_actions(&self) -> Vec<Item> {
            vec![Item {
                id: ItemId("options:new".into()),
                provider: ProviderId("options".into()),
                title: "Add an option from a link".into(),
                subtitle: Some("paste a link".into()),
                keywords: vec![],
                icon: None,
                score: 0.,
                payload: serde_json::Value::Null,
            }]
        }
        fn description(&self) -> &str {
            "Options that ask for a value"
        }
        fn kind(&self) -> &str {
            "option"
        }
        fn presentation(&self, _: &Item) -> crate::service::ItemPresentation {
            crate::service::ItemPresentation {
                kind: "option".into(),
                icon: None,
                content: vec![],
                data: None,
            }
        }
        fn action_input(
            &self,
            item: &Item,
            action: &Action,
        ) -> Option<crate::protocol::ActionInput> {
            if item.id.0 == "options:new" && action.id.0 == "add" {
                return Some(crate::protocol::ActionInput {
                    id: "link".into(),
                    kind: crate::protocol::ACTION_INPUT_TEXT.into(),
                    title: "Add an option".into(),
                    label: "Option link".into(),
                    placeholder: Some("https://example.com/<name>".into()),
                    submit_label: "Add".into(),
                    options: vec![],
                });
            }
            if item.id.0.ends_with("ins") {
                Some(crate::protocol::ActionInput {
                    id: "url".into(),
                    kind: crate::protocol::ACTION_INPUT_TEXT.into(),
                    title: "Install an option".into(),
                    label: "Repository URL".into(),
                    placeholder: Some("https://github.com/<owner>/<repo>".into()),
                    submit_label: "Install".into(),
                    options: vec![],
                })
            } else {
                Some(crate::protocol::ActionInput {
                    id: "slug".into(),
                    kind: crate::protocol::ACTION_INPUT_SELECT.into(),
                    title: "Remove an option".into(),
                    label: "Choose what to remove".into(),
                    placeholder: None,
                    submit_label: "Continue".into(),
                    options: ["aura", "jade"]
                        .into_iter()
                        .map(|value| crate::protocol::ActionInputOption {
                            value: value.into(),
                            label: value.to_uppercase(),
                        })
                        .collect(),
                })
            }
        }
        fn action_confirmation(&self, item: &Item, _: &Action) -> Option<String> {
            // Only the destructive row is staged; a scope command runs as soon
            // as its field is submitted, like theme install does.
            (item.id.0 == "options:rem")
                .then(|| "Are you sure you want to remove this option?".into())
        }
    }

    /// A latch a test opens when a service activation may finish. The wait is
    /// bounded, so a failing test never leaves the service worker joined
    /// forever on a gate nobody opens.
    #[derive(Clone, Default)]
    struct Gate(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);
    impl Gate {
        fn open(&self) {
            let (lock, signal) = &*self.0;
            let mut ready = lock.lock().unwrap();
            *ready = true;
            signal.notify_all();
        }
        fn wait(&self) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let (lock, signal) = &*self.0;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                if std::time::Instant::now() >= deadline {
                    return;
                }
                let (guard, timeout) = signal
                    .wait_timeout(ready, std::time::Duration::from_millis(200))
                    .unwrap();
                ready = guard;
                if timeout.timed_out() && std::time::Instant::now() >= deadline {
                    return;
                }
            }
        }
    }

    /// One row whose activation blocks on a gate, so a test can draw the
    /// launcher while a service action is in flight. Its reply is the same
    /// refresh a theme install ends with.
    struct SlowProvider {
        gate: Gate,
    }
    impl Provider for SlowProvider {
        fn id(&self) -> ProviderId {
            ProviderId("slow".into())
        }
        fn name(&self) -> &str {
            "Slow"
        }
        fn search(&self, _: &SearchQuery, _: &SearchContext) -> Result<Vec<Item>> {
            Ok(vec![Item {
                id: ItemId("slow:one".into()),
                provider: ProviderId("slow".into()),
                title: "Slow action".into(),
                subtitle: Some("gated".into()),
                keywords: vec![],
                icon: None,
                score: 0.,
                payload: serde_json::Value::Null,
            }])
        }
        fn actions(&self, _: &Item) -> Vec<Action> {
            vec![Action {
                id: ActionId("run".into()),
                title: "Run slowly".into(),
            }]
        }
        fn activate(&self, _: &Item, _: &Action) -> Result<ActionOutcome> {
            self.gate.wait();
            Ok(ActionOutcome::RefreshSearch)
        }
    }
    impl crate::service::ServiceProvider for SlowProvider {
        fn description(&self) -> &str {
            "One action that takes as long as the test says"
        }
        fn kind(&self) -> &str {
            "slow"
        }
        fn presentation(&self, _: &Item) -> crate::service::ItemPresentation {
            crate::service::ItemPresentation {
                kind: "slow".into(),
                icon: None,
                content: vec![],
                data: None,
            }
        }
    }

    fn slow_service(gate: Gate) -> FixtureService {
        let provider: Arc<dyn crate::service::ServiceProvider> = Arc::new(SlowProvider { gate });
        let service = crate::service::Service::new(
            vec![(provider, crate::core::ProviderConfig::default())],
            Arc::new(HistoryStore::in_memory().unwrap()),
        )
        .unwrap();
        FixtureService::with_service(service)
    }

    fn open_slow(cx: &mut TestAppContext, server: &FixtureService) -> WindowHandle<Launcher> {
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.show(window, cx);
                    launcher.replace_query("slow".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "slow row", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "slow:one")
        });
        window
    }

    fn draw_slow_launcher(
        window: WindowHandle<Launcher>,
        cx: &mut TestAppContext,
    ) -> (VisualTestContext, gpui::Bounds<gpui::Pixels>) {
        let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        let view = window.root(cx).unwrap();
        let mut visual = VisualTestContext::from_window(*window, cx);
        visual.simulate_resize(bounds.size);
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::Definite(bounds.size.height),
            ),
            |_, _| view.clone().into_any_element(),
        );
        (visual, bounds)
    }

    fn option_service(activated: Recorded) -> FixtureService {
        let provider: Arc<dyn crate::service::ServiceProvider> =
            Arc::new(OptionProvider { activated });
        let service = crate::service::Service::new(
            vec![(provider, crate::core::ProviderConfig::default())],
            Arc::new(HistoryStore::in_memory().unwrap()),
        )
        .unwrap();
        FixtureService::with_service(service)
    }

    fn open_options(cx: &mut TestAppContext, server: &FixtureService) -> WindowHandle<Launcher> {
        let window = open_service(cx, &server.socket());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.show(window, cx);
                    // "an" matches both option titles without naming the
                    // provider, so the home view lists results rather than
                    // narrowing to the provider row.
                    launcher.replace_query("an".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "option rows", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .filter(|item| item.provider.0 == "options")
                    .count()
                    == 2
        });
        window
    }

    /// Navigates from the home view into the options provider's own scope, which
    /// is the only place its page commands are published.
    fn enter_options_scope(cx: &mut TestAppContext, window: &WindowHandle<Launcher>) {
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.show(window, cx);
                    launcher.replace_query(String::new(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, window, "provider menu", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "options")
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.id.0 == "options")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        poll_service_until(cx, window, "options scope", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .filter(|item| item.provider.0 == "options")
                    .count()
                    == 2
        });
    }

    fn select_option(launcher: &mut Launcher, id: &str) {
        let item = launcher
            .state
            .items
            .iter()
            .find(|item| item.id.0 == id)
            .unwrap()
            .clone();
        launcher
            .state
            .selection
            .reconcile(std::slice::from_ref(&item));
        launcher.refresh_actions();
    }

    #[gpui::test]
    fn the_theme_scope_keeps_its_commands_out_of_the_strip(cx: &mut TestAppContext) {
        let palette = watched_palette("#010203", "#7aa2f7", "#101112");
        let catalog = crate::service::ThemeCatalog::from_palettes(vec![palette]).unwrap();
        let active = crate::service::ThemerState::fixture();
        let server = catalog_service_with_apply(catalog, active, true);
        let window = open_service(cx, &server.socket());
        let view = window.root(cx).unwrap();
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| launcher.show(window, cx))
                .unwrap()
        });
        poll_service_until(cx, &window, "themes home row", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "themes")
        });
        // Entering the scope lists the pack and only the pack: the two commands
        // belong to the page, not to its strip.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.id.0 == "themes")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "themes scope", |launcher| {
            !launcher.state.searching
                && launcher
                    .service
                    .as_ref()
                    .is_some_and(|service| !service.scope_actions().is_empty())
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            let ids: Vec<&str> = launcher
                .state
                .items
                .iter()
                .map(|item| item.id.0.as_str())
                .collect();
            assert_eq!(ids, ["themes:watched"], "the strip is palettes only");
            assert!(launcher.is_filmstrip());
            assert!(launcher.is_palette_strip());
            assert_eq!(launcher.strip_geometry().width(), THEME_STRIP.width());

            // The commands are the page's, in the provider's own words, and the
            // selected card's Apply comes first so Return still applies.
            let panel: Vec<String> = launcher
                .actions
                .iter()
                .map(|entry| entry.action.title.clone())
                .collect();
            assert_eq!(
                panel,
                [
                    "Apply theme",
                    "Install a theme from GitHub…",
                    "Uninstall a theme…"
                ]
            );
            assert_eq!(launcher.actions[1].item.id.0, "themes:install");
            assert_eq!(launcher.actions[2].item.id.0, "themes:uninstall");
        });
        let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        let mut visual = VisualTestContext::from_window(*window, cx);
        visual.simulate_resize(bounds.size);
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::Definite(bounds.size.height),
            ),
            |_, _| view.clone().into_any_element(),
        );
        assert!(
            visual
                .debug_bounds(Box::leak("filmstrip-tile-0".to_string().into_boxed_str()))
                .is_some(),
            "the pack frame is painted"
        );
        assert!(
            visual
                .debug_bounds(Box::leak("filmstrip-tile-1".to_string().into_boxed_str()))
                .is_none(),
            "no command frame follows the pack"
        );
    }

    #[gpui::test]
    fn the_theme_scope_paints_a_failure_above_the_strip(cx: &mut TestAppContext) {
        let palette = watched_palette("#010203", "#7aa2f7", "#101112");
        let catalog = crate::service::ThemeCatalog::from_palettes(vec![palette]).unwrap();
        let active = crate::service::ThemerState::fixture();
        let server = catalog_service_with(catalog, active, true);
        let window = open_service(cx, &server.socket());
        let view = window.root(cx).unwrap();
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| launcher.show(window, cx))
                .unwrap()
        });
        poll_service_until(cx, &window, "themes home row", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "themes")
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.id.0 == "themes")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "themes scope", |launcher| {
            !launcher.state.searching && launcher.state.items.len() == 1 && launcher.is_filmstrip()
        });
        // A strip has no list to hang a status line on, so a failed command still
        // gets its own line inside the fixed band. Traffic still in
        // flight for the scope transition can rewrite the status line after it
        // is staged; every event is consumed once, so restage and redraw until
        // a frame actually paints the failure.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            pump_service(cx, &window);
            cx.update(|cx| {
                window
                    .update(cx, |launcher, window, _| {
                        launcher.error = Some("The theme helper failed or did not finish.".into());
                        launcher.resize_window(window);
                    })
                    .unwrap()
            });
            let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
            let mut visual = VisualTestContext::from_window(*window, cx);
            visual.simulate_resize(bounds.size);
            visual.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(bounds.size.height),
                ),
                |_, _| view.clone().into_any_element(),
            );
            if visual.debug_bounds("launcher-error").is_some() {
                cx.read(|cx| {
                    assert_eq!(
                        f32::from(px(window
                            .read(cx)
                            .unwrap()
                            .strip_geometry()
                            .window_height())),
                        f32::from(bounds.size.height)
                    );
                });
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the failure is never painted above the strip"
            );
        }
    }

    #[gpui::test]
    fn a_scope_command_lives_in_the_actions_panel_and_opens_its_dialog(cx: &mut TestAppContext) {
        let activated: Recorded = Default::default();
        let server = option_service(activated.clone());
        let window = open_service(cx, &server.socket());
        enter_options_scope(cx, &window);
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:ins");
                    // The panel is the row's own actions first, then the page's.
                    launcher.on_actions(&OpenActions, window, cx);
                    let titles: Vec<&str> = launcher
                        .actions
                        .iter()
                        .map(|entry| entry.action.title.as_str())
                        .collect();
                    assert_eq!(titles, ["Install from GitHub", "Add an option from a link"]);
                    assert_eq!(launcher.state.screen, Some(Screen::Actions));

                    // Choosing the command opens the field the provider published
                    // for it, and the command — not the selected row — is its
                    // subject.
                    launcher.on_move_down(&MoveDown, window, cx);
                    launcher.on_confirm(&Confirm, window, cx);
                    let pending = launcher.pending_input.as_ref().expect("command dialog");
                    assert_eq!(pending.item.id.0, "options:new");
                    assert_eq!(pending.action.id.0, "add");
                    assert_eq!(pending.field.id, "link");
                    assert_eq!(
                        launcher
                            .state
                            .selection
                            .selected()
                            .map(|(_, id)| id.to_owned()),
                        Some("options:ins".to_string()),
                        "a command runs without disturbing the selection"
                    );
                })
                .unwrap()
        });
        assert!(activated.lock().unwrap().is_empty());
    }

    #[gpui::test]
    fn a_scope_command_sends_the_value_its_dialog_collected(cx: &mut TestAppContext) {
        let activated: Recorded = Default::default();
        let server = option_service(activated.clone());
        let window = open_service(cx, &server.socket());
        enter_options_scope(cx, &window);
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:ins");
                    launcher.on_actions(&OpenActions, window, cx);
                    launcher.on_move_down(&MoveDown, window, cx);
                    launcher.on_confirm(&Confirm, window, cx);
                    assert!(launcher.pending_input.is_some(), "command dialog");
                    launcher.dialog_input.update(cx, |input, cx| {
                        input.set_text("https://github.com/owner/aura".into(), cx)
                    });
                    launcher.on_confirm(&Confirm, window, cx);
                    assert!(
                        launcher.pending_input.is_none(),
                        "the dialog closes on submit"
                    );
                    assert!(
                        launcher
                            .service
                            .as_ref()
                            .unwrap()
                            .pending_confirmation
                            .is_none(),
                        "a command without a prompt is sent immediately"
                    );
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "command activation", |_| {
            activated.lock().unwrap().len() == 1
        });
        cx.run_until_parked();
        let recorded = activated.lock().unwrap().clone();
        assert_eq!(
            recorded.len(),
            1,
            "{:?}",
            cx.read(|cx| window.read(cx).unwrap().error.clone())
        );
        assert_eq!(recorded[0].0, "options:new");
        assert_eq!(
            recorded[0].1,
            [(
                "link".to_owned(),
                "https://github.com/owner/aura".to_owned()
            )]
            .into_iter()
            .collect()
        );
    }

    #[gpui::test]
    fn a_failed_command_reports_itself_in_the_actions_panel(cx: &mut TestAppContext) {
        let activated: Recorded = Default::default();
        let server = option_service(activated);
        let window = open_service(cx, &server.socket());
        let view = window.root(cx).unwrap();
        enter_options_scope(cx, &window);
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:ins");
                    launcher.on_actions(&OpenActions, window, cx);
                    launcher.error = Some("The theme helper failed or did not finish.".into());
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        let mut visual = VisualTestContext::from_window(*window, cx);
        visual.simulate_resize(bounds.size);
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::Definite(bounds.size.height),
            ),
            |_, _| view.clone().into_any_element(),
        );
        assert!(
            visual.debug_bounds("launcher-error").is_some(),
            "the panel says why the command failed"
        );
    }

    #[gpui::test]
    fn tab_and_return_still_belong_to_the_selected_row(cx: &mut TestAppContext) {
        let activated: Recorded = Default::default();
        let server = option_service(activated.clone());
        let window = open_service(cx, &server.socket());
        enter_options_scope(cx, &window);
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:ins");
                    assert_eq!(launcher.actions.len(), 2);
                    // Tab is the shortcut for the selection's own action: with a
                    // single one it does nothing, and it never opens a command.
                    launcher.on_next_action(&NextAction, window, cx);
                    assert!(launcher.pending_input.is_none());
                    assert!(launcher.activation_in_flight.is_none());

                    // Return runs the selection's first action, not the command
                    // the page publishes behind it.
                    launcher.on_confirm(&Confirm, window, cx);
                    assert!(
                        launcher.pending_input.is_some(),
                        "own action asks for a value"
                    );
                    assert_eq!(
                        launcher.pending_input.as_ref().unwrap().item.id.0,
                        "options:ins"
                    );
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn service_action_input_dialog_collects_a_text_value_before_invoking(cx: &mut TestAppContext) {
        let activated: Recorded = Default::default();
        let server = option_service(activated.clone());
        let window = open_options(cx, &server);

        // The option is reachable through the actions panel, and choosing it
        // opens the provider's dialog instead of sending anything.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:ins");
                    launcher.on_actions(&OpenActions, window, cx);
                    assert_eq!(launcher.state.screen, Some(Screen::Actions));
                    assert_eq!(launcher.actions[0].action.title, "Install from GitHub");
                    launcher.on_confirm(&Confirm, window, cx);
                    let pending = launcher.pending_input.as_ref().expect("dialog opened");
                    assert_eq!(pending.field.title, "Install an option");
                    assert_eq!(pending.field.label, "Repository URL");
                    assert!(launcher.service.as_ref().unwrap().pending_action.is_none());
                })
                .unwrap()
        });
        assert!(activated.lock().unwrap().is_empty(), "nothing is sent yet");

        // Return with an empty field keeps the dialog up and says what is missing.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_confirm(&Confirm, window, cx);
                    assert!(launcher.pending_input.is_some());
                    assert_eq!(
                        launcher.error.as_deref(),
                        Some("Repository URL is required.")
                    );
                })
                .unwrap()
        });
        assert!(activated.lock().unwrap().is_empty());

        // Typing a value and pressing Return sends exactly it, once.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.dialog_input.update(cx, |input, cx| {
                        input.set_text("https://github.com/owner/aura".into(), cx)
                    });
                    launcher.on_confirm(&Confirm, window, cx);
                    assert!(launcher.pending_input.is_none());
                    assert!(launcher.error.is_none());
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "text activation", |_| {
            activated.lock().unwrap().len() == 1
        });
        cx.run_until_parked();
        let recorded = activated.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "options:ins");
        assert_eq!(
            recorded[0].1,
            [("url".to_owned(), "https://github.com/owner/aura".to_owned())]
                .into_iter()
                .collect()
        );
    }

    #[gpui::test]
    fn service_choice_dialog_moves_then_consent_carries_the_choice(cx: &mut TestAppContext) {
        let activated: Recorded = Default::default();
        let server = option_service(activated.clone());
        let window = open_options(cx, &server);

        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:rem");
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    let pending = launcher.pending_input.as_ref().expect("choice dialog");
                    assert!(pending.field.is_select());
                    assert_eq!(pending.field.options.len(), 2);
                    // The choice list is modal: arrows move it, not the results.
                    launcher.on_move_down(&MoveDown, window, cx);
                    assert_eq!(launcher.pending_input.as_ref().unwrap().index, 1);
                    launcher.on_move_down(&MoveDown, window, cx);
                    assert_eq!(launcher.pending_input.as_ref().unwrap().index, 0);
                    launcher.on_move_up(&MoveUp, window, cx);
                    assert_eq!(launcher.pending_input.as_ref().unwrap().index, 1);
                })
                .unwrap()
        });
        assert!(activated.lock().unwrap().is_empty());

        // Submitting the choice asks for consent, and the collected value is
        // held with the staged action rather than sent early.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_confirm(&Confirm, window, cx);
                    assert!(launcher.pending_input.is_none());
                    let staged = launcher
                        .service
                        .as_ref()
                        .unwrap()
                        .pending_confirmation
                        .clone()
                        .expect("consent staged");
                    assert_eq!(
                        staged.prompt,
                        "Are you sure you want to remove this option?"
                    );
                    assert_eq!(staged.input.get("slug").map(String::as_str), Some("jade"));
                })
                .unwrap()
        });
        assert!(
            activated.lock().unwrap().is_empty(),
            "consent is not implied"
        );
        // Escape drops the staged action; the value is gone with it.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_escape(&Escape, window, cx);
                    assert!(
                        launcher
                            .service
                            .as_ref()
                            .unwrap()
                            .pending_confirmation
                            .is_none()
                    );
                })
                .unwrap()
        });
        assert!(activated.lock().unwrap().is_empty());

        // A second run confirms, and the invocation carries the choice.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:rem");
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    launcher.on_confirm(&Confirm, window, cx);
                    launcher.on_confirm(&Confirm, window, cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &window, "choice activation", |_| {
            activated.lock().unwrap().len() == 1
        });
        cx.run_until_parked();
        let recorded = activated.lock().unwrap().clone();
        assert_eq!(recorded[0].0, "options:rem");
        assert_eq!(
            recorded[0].1,
            [("slug".to_owned(), "aura".to_owned())]
                .into_iter()
                .collect()
        );
    }

    #[gpui::test]
    fn service_action_input_dialog_paints_the_providers_words(cx: &mut TestAppContext) {
        let activated: Recorded = Default::default();
        let server = option_service(activated.clone());
        let window = open_options(cx, &server);
        let view = window.root(cx).unwrap();

        // The choice dialog: the provider's title, label, choices and submit text.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:rem");
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        let mut visual = VisualTestContext::from_window(*window, cx);
        visual.simulate_resize(bounds.size);
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::Definite(bounds.size.height),
            ),
            |_, _| view.clone().into_any_element(),
        );
        let dialog = visual
            .debug_bounds("service-input-dialog")
            .expect("the provider dialog is painted");
        let title = visual.debug_bounds("service-input-title").unwrap();
        let label = visual.debug_bounds("service-input-label").unwrap();
        let first = visual.debug_bounds("service-input-option-0").unwrap();
        let second = visual.debug_bounds("service-input-option-1").unwrap();
        let submit = visual.debug_bounds("service-input-submit").unwrap();
        assert!(title.top() >= dialog.top());
        assert!(label.top() >= title.bottom() - px(1.));
        assert!(first.top() >= label.bottom() - px(1.));
        assert!(second.top() >= first.bottom() - px(1.));
        assert!(submit.top() >= second.bottom() - px(1.));
        assert!(submit.bottom() <= dialog.bottom() + px(1.));
        // Both choices are on screen, so a picker never has to guess.
        assert!((first.size.height - second.size.height).abs() <= px(1.));
    }

    #[gpui::test]
    fn the_running_row_spins_inside_its_box_until_the_reply_lands(cx: &mut TestAppContext) {
        let gate = Gate::default();
        let server = slow_service(gate.clone());
        let window = open_slow(cx, &server);

        // Baseline height: one row, no error.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, _| launcher.resize_window(window))
                .unwrap()
        });
        let before = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());

        // Return on the row sends the action. The service holds its reply at
        // the gate, so the launcher is drawn mid-download.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.id.0 == "slow:one")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    launcher.activate(item, launcher.actions[0].action.clone(), cx);
                    assert!(launcher.activation_in_flight.is_some());
                    assert_eq!(
                        launcher.activation_anchor,
                        Some(("slow".into(), "slow:one".into(), "run".into()))
                    );
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let during = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        assert_eq!(
            during.size.height, before.size.height,
            "the running row reserves no extra window height"
        );

        // The spinner is painted inside the row that launched the action.
        let (mut visual, drawn) = draw_slow_launcher(window, cx);
        assert_eq!(drawn.size.height, during.size.height);
        let row = visual.debug_bounds("suggestion-slow:one").expect("the row");
        let spinner = visual
            .debug_bounds("suggestion-running-slow:one")
            .expect("the running row carries the spinner");
        assert!(
            spinner.left() >= row.left(),
            "spinner is inside the row box"
        );
        assert!(
            spinner.right() <= row.right(),
            "spinner is inside the row box"
        );
        assert!(spinner.top() >= row.top(), "spinner is inside the row box");
        assert!(
            spinner.bottom() <= row.bottom(),
            "spinner is inside the row box"
        );

        // The reply lands: the refresh replaces the query, the wait ends and
        // the row stops carrying the spinner.
        gate.open();
        poll_service_until(cx, &window, "action reply", |launcher| {
            launcher.activation_in_flight.is_none() && !launcher.state.searching
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, _| launcher.resize_window(window))
                .unwrap()
        });
        let after = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        assert_eq!(
            after.size.height, before.size.height,
            "the window never changed height while the action ran"
        );

        // A settled view paints no running row: a second window on the same
        // service is drawn once, after the reply, and its first frame has
        // nothing running in it.
        let second = open_service(cx, &server.socket());
        cx.update(|cx| {
            second
                .update(cx, |launcher, window, cx| {
                    launcher.show(window, cx);
                    launcher.replace_query("slow".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        poll_service_until(cx, &second, "second window's row", |launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.id.0 == "slow:one")
        });
        let (mut visual, _) = draw_slow_launcher(second, cx);
        assert!(
            visual.debug_bounds("suggestion-running-slow:one").is_none(),
            "an idle row carries no spinner"
        );
    }

    #[gpui::test]
    fn service_text_dialog_paints_the_providers_placeholder(cx: &mut TestAppContext) {
        let activated: Recorded = Default::default();
        let server = option_service(activated.clone());
        let window = open_options(cx, &server);
        let view = window.root(cx).unwrap();
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:ins");
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        let mut visual = VisualTestContext::from_window(*window, cx);
        visual.simulate_resize(bounds.size);
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::Definite(bounds.size.height),
            ),
            |_, _| view.clone().into_any_element(),
        );
        let dialog = visual
            .debug_bounds("service-input-dialog")
            .expect("the text dialog is painted");
        // The dialog's own field owns the keyboard, so typing lands in the
        // value that is sent back rather than in the search query.
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    assert!(
                        launcher
                            .dialog_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window),
                        "the dialog field takes focus"
                    );
                })
                .unwrap()
        });
        let placeholder = visual
            .debug_bounds("service-input-placeholder")
            .expect("the provider placeholder is painted");
        assert!(placeholder.top() >= dialog.top());
        // A text field carries no choices and no chooseable rows.
        assert!(visual.debug_bounds("service-input-option-0").is_none());
        assert!(visual.debug_bounds("service-input-submit").is_some());
        assert!(visual.debug_bounds("service-input-cancel").is_some());
        assert!(activated.lock().unwrap().is_empty());
    }

    #[gpui::test]
    fn service_action_input_dialog_is_cancelled_by_escape_and_blocks_navigation(
        cx: &mut TestAppContext,
    ) {
        let activated: Recorded = Default::default();
        let server = option_service(activated.clone());
        let window = open_options(cx, &server);

        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    select_option(launcher, "options:ins");
                    launcher.activate(
                        launcher.actions[0].item.clone(),
                        launcher.actions[0].action.clone(),
                        cx,
                    );
                    assert!(launcher.pending_input.is_some());
                    let selected = launcher
                        .state
                        .selection
                        .selected()
                        .map(|(provider, id)| (provider.to_owned(), id.to_owned()));
                    launcher.on_move_down(&MoveDown, window, cx);
                    assert_eq!(
                        launcher
                            .state
                            .selection
                            .selected()
                            .map(|(provider, id)| (provider.to_owned(), id.to_owned())),
                        selected,
                        "the dialog freezes selection"
                    );
                    launcher.on_escape(&Escape, window, cx);
                    assert!(launcher.pending_input.is_none());
                })
                .unwrap()
        });
        assert!(activated.lock().unwrap().is_empty());
    }

    #[gpui::test]
    fn service_staged_confirmation_is_dropped_when_the_view_changes(cx: &mut TestAppContext) {
        let activations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server = confirmation_service(activations.clone());
        let window = open_confirmable(cx, &server);
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    select_confirmable(launcher, cx);
                    assert!(
                        launcher
                            .service
                            .as_ref()
                            .unwrap()
                            .pending_confirmation
                            .is_some()
                    );
                    // A new query starts a new view; old consent must not survive it.
                    launcher.replace_query("apply".into(), cx);
                    launcher.start_search(cx);
                    assert!(
                        launcher
                            .service
                            .as_ref()
                            .unwrap()
                            .pending_confirmation
                            .is_none()
                    );
                })
                .unwrap()
        });
        assert_eq!(activations.load(std::sync::atomic::Ordering::SeqCst), 0);
        poll_service_until(cx, &window, "reloaded results", |launcher| {
            !launcher.state.searching && !launcher.state.items.is_empty()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    assert!(launcher.service.as_mut().unwrap().confirm().is_err());
                })
                .unwrap()
        });
        assert_eq!(activations.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[gpui::test]
    fn service_confirmation_prompt_is_painted_as_plain_text(cx: &mut TestAppContext) {
        let activations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server = confirmation_service(activations.clone());
        let window = open_confirmable(cx, &server);
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    select_confirmable(launcher, cx);
                    launcher.options.width = 480.;
                })
                .unwrap()
        });
        let view = window.root(cx).unwrap();
        let mut visual = VisualTestContext::from_window(*window, cx);
        visual.simulate_resize(size(px(480.), px(360.)));
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(480.)),
                AvailableSpace::Definite(px(360.)),
            ),
            |_, _| view.clone().into_any_element(),
        );
        assert!(
            visual.debug_bounds("service-confirmation").is_some(),
            "a confirmation panel is painted"
        );
        assert!(
            visual.debug_bounds("service-confirmation-prompt").is_some(),
            "the provider prompt is painted as plain text"
        );
        assert!(
            visual.debug_bounds("service-confirmation-apply").is_some(),
            "the explicit apply affordance is painted"
        );
        assert!(
            visual.debug_bounds("service-confirmation-cancel").is_some(),
            "the cancel affordance is painted"
        );
    }

    #[gpui::test]
    fn service_theme_state_is_delivered_and_repaints_the_input(cx: &mut TestAppContext) {
        let server = FixtureService::start();
        let window = open_service(cx, &server.socket());
        poll_service_until(cx, &window, "fixture theme", |launcher| {
            launcher.theme != theme()
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(
                launcher
                    .search_input
                    .read(cx)
                    .theme_matches(&launcher.theme),
                "the search input paints with the window palette"
            );
            assert!(
                launcher.theme_error.is_none(),
                "the fixture palette is valid"
            );
            // The window is solid: every role is opaque, including a palette
            // that still carries an alpha byte.
            assert_eq!(launcher.theme.background.a, 1.0);
            assert_eq!(launcher.theme.foreground.a, 1.0);
        });
    }

    #[gpui::test]
    fn service_theme_state_applies_without_search_and_keeps_last_good(cx: &mut TestAppContext) {
        let themes = tempfile::tempdir().unwrap();
        let first = watched_palette("#010203", "#040506", "#070809");
        write_theme(themes.path(), &first);
        let server = watched_service(themes.path());
        let window = open_service(cx, &server.socket());
        let first_theme = Theme::from_palette(&first);
        poll_service_until(cx, &window, "first palette", |launcher| {
            launcher.theme == first_theme
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(
                launcher.state.generation, 0,
                "theme delivery needs no search"
            );
            assert!(launcher.service.as_ref().unwrap().search_request.is_none());
            assert!(launcher.search_input.read(cx).theme_matches(&first_theme));
        });

        // Cancellation must not undo a delivered palette, and a later event still applies.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| launcher.hide(cx))
                .unwrap()
        });
        let second = watched_palette("#0a0b0c", "#0d0e0f", "#101112");
        write_theme(themes.path(), &second);
        let second_theme = Theme::from_palette(&second);
        poll_service_until(cx, &window, "second palette", |launcher| {
            launcher.theme == second_theme
        });

        // A malformed replacement keeps the last good palette and reports why.
        std::fs::write(themes.path().join("current.json"), b"{\"schema\":1}").unwrap();
        poll_service_until(cx, &window, "stale theme error", |launcher| {
            launcher.theme_error.is_some()
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(
                launcher.theme, second_theme,
                "last good palette is retained"
            );
            assert!(
                launcher.error.is_none(),
                "a theme problem must not overwrite the query error surface"
            );
        });

        // A fresh valid palette clears the error again.
        let third = watched_palette("#131415", "#161718", "#191a1b");
        write_theme(themes.path(), &third);
        let third_theme = Theme::from_palette(&third);
        poll_service_until(cx, &window, "third palette", |launcher| {
            launcher.theme == third_theme && launcher.theme_error.is_none()
        });
    }

    #[gpui::test]
    fn missing_palette_keeps_the_embedded_default_and_records_the_error(cx: &mut TestAppContext) {
        let themes = tempfile::tempdir().unwrap();
        std::fs::write(themes.path().join("current.json"), b"not json").unwrap();
        let server = watched_service(themes.path());
        let window = open_service(cx, &server.socket());
        poll_service_until(cx, &window, "theme error", |launcher| {
            launcher.theme_error.is_some()
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(
                launcher.theme,
                theme(),
                "no palette means the embedded default"
            );
            assert!(launcher.service.as_ref().unwrap().search_request.is_none());
        });
    }

    #[gpui::test]
    fn service_theme_state_is_independent_per_window(cx: &mut TestAppContext) {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let palette_a = watched_palette("#010203", "#040506", "#070809");
        let palette_b = watched_palette("#a0b0c0", "#d0e0f0", "#ffffff");
        write_theme(dir_a.path(), &palette_a);
        write_theme(dir_b.path(), &palette_b);
        let server_a = watched_service(dir_a.path());
        let server_b = watched_service(dir_b.path());
        let window_a = open_service(cx, &server_a.socket());
        let window_b = open_service(cx, &server_b.socket());
        let theme_a = Theme::from_palette(&palette_a);
        let theme_b = Theme::from_palette(&palette_b);
        poll_service_until(cx, &window_a, "window A palette", |launcher| {
            launcher.theme == theme_a
        });
        poll_service_until(cx, &window_b, "window B palette", |launcher| {
            launcher.theme == theme_b
        });
        assert_ne!(theme_a, theme_b);

        // Changing one window's source must not recolor the other window.
        let palette_a2 = watched_palette("#111213", "#141516", "#171819");
        write_theme(dir_a.path(), &palette_a2);
        let theme_a2 = Theme::from_palette(&palette_a2);
        poll_service_until(cx, &window_a, "window A palette update", |launcher| {
            launcher.theme == theme_a2
        });
        cx.read(|cx| {
            assert_eq!(
                window_b.read(cx).unwrap().theme,
                theme_b,
                "a second window keeps its own palette"
            );
        });
    }

    #[gpui::test]
    fn service_icons_render_on_cold_and_warm_views_without_embedded_backend(
        cx: &mut TestAppContext,
    ) {
        #[derive(Default)]
        struct FakePlatform;
        impl Platform for FakePlatform {
            fn launch_application(&self, _: &std::path::Path) -> anyhow::Result<()> {
                unreachable!()
            }
            fn reveal_in_finder(&self, _: &std::path::Path) -> anyhow::Result<()> {
                unreachable!()
            }
            fn open_url(&self, _: &str) -> anyhow::Result<()> {
                unreachable!()
            }
            fn copy_text(&self, _: &str) -> anyhow::Result<()> {
                unreachable!()
            }
        }
        struct FakeResolver(AtomicUsize);
        impl IconResolver for FakeResolver {
            fn resolve(
                &self,
                _: &std::path::Path,
            ) -> anyhow::Result<Option<ApplicationIconPixels>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(Some(ApplicationIconPixels {
                    bgra: vec![1, 2, 3, 255],
                    width: 1,
                    height: 1,
                }))
            }
        }

        let resolver = Arc::new(FakeResolver(AtomicUsize::new(0)));
        let app = Application {
            path: "/Applications/Fixture App.app".into(),
            bundle_id: Some("test.fixture-app".into()),
            display_name: "Fixture App".into(),
            unlocalized_name: None,
            executable_name: Some("Fixture App".into()),
            icon_path: None,
        };
        let provider =
            crate::providers::apps::ApplicationProvider::new(vec![app], Arc::new(FakePlatform));
        let service = application_service(
            provider,
            crate::core::ProviderConfig::default(),
            Arc::new(HistoryStore::in_memory().unwrap()),
            resolver.clone(),
        )
        .unwrap();
        let server = FixtureService::with_service(service);
        let window = cx.update(|cx| {
            open_service_launcher(
                &server.socket(),
                LauncherOptions {
                    width: 680.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.hide_window = false;
                    launcher.show(window, cx);
                    launcher.replace_query("Fixture App".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });

        let wait_for_icon = |cx: &mut TestAppContext, window: &WindowHandle<Launcher>| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                cx.update(|cx| {
                    window
                        .update(cx, |launcher, _, cx| launcher.poll_service(cx))
                        .unwrap()
                });
                let ready = cx.read(|cx| {
                    let launcher = window.read(cx).unwrap();
                    !launcher.state.searching
                        && launcher
                            .state
                            .items
                            .iter()
                            .any(|item| item.title == "Fixture App")
                        && launcher
                            .icon_cache
                            .keys()
                            .any(|key| key.to_string_lossy().starts_with("image://maccer-icons/"))
                });
                if ready {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "fixture app icon did not reach GPUI cache"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let assert_icon_state = |cx: &TestAppContext| {
            cx.read(|cx| {
                let launcher = window.read(cx).unwrap();
                let item = launcher.state.items.iter().find(|item| item.title == "Fixture App").unwrap();
                assert!(launcher.coordinator.is_none());
                assert!(launcher.history.is_none());
                assert!(launcher.paste_backend.is_none());
                assert!(launcher.icon_loading.is_empty());
                assert!(matches!(item.icon, Some(crate::core::IconDescriptor::Text(ref text)) if !text.starts_with("image://maccer-icons/")));
                let source = launcher.service.as_ref().unwrap().icon_sources
                    .get(&(item.provider.0.clone(), item.id.0.clone())).unwrap();
                assert!(source.starts_with("image://maccer-icons/"));
                assert!(launcher.icon_cache.contains_key(&PathBuf::from(source)));
                let token = source.rsplit('/').next().unwrap();
                let pixels = launcher.service.as_ref().unwrap().icon(token).unwrap();
                assert_eq!((pixels.width, pixels.height), (1, 1));
                assert_eq!(pixels.bgra, [1, 2, 3, 255]);
            });
        };

        wait_for_icon(cx, &window);
        assert_icon_state(cx);
        assert_eq!(resolver.0.load(Ordering::SeqCst), 1);

        cx.update(|cx| {
            window
                .update(cx, |launcher, cx, gpui_cx| {
                    launcher.icon_cache.clear();
                    launcher.replace_query("Fixture App".into(), gpui_cx);
                    launcher.start_search(gpui_cx);
                    let _ = cx;
                })
                .unwrap()
        });
        wait_for_icon(cx, &window);
        assert_icon_state(cx);
        assert_eq!(
            resolver.0.load(Ordering::SeqCst),
            1,
            "warm asset must come from service cache"
        );
    }

    #[gpui::test]
    fn queue_full_cancel_keeps_reopened_service_search_current(cx: &mut TestAppContext) {
        use std::sync::{Condvar, Mutex};

        struct BlockingPlatform {
            entered: AtomicUsize,
            released: Mutex<bool>,
            changed: Condvar,
        }
        impl Platform for BlockingPlatform {
            fn launch_application(&self, _: &std::path::Path) -> anyhow::Result<()> {
                self.entered.fetch_add(1, Ordering::SeqCst);
                self.changed.notify_all();
                let mut released = self.released.lock().unwrap();
                while !*released {
                    released = self.changed.wait(released).unwrap();
                }
                Ok(())
            }
            fn reveal_in_finder(&self, _: &std::path::Path) -> anyhow::Result<()> {
                unreachable!()
            }
            fn open_url(&self, _: &str) -> anyhow::Result<()> {
                unreachable!()
            }
            fn copy_text(&self, _: &str) -> anyhow::Result<()> {
                unreachable!()
            }
        }

        let platform = Arc::new(BlockingPlatform {
            entered: AtomicUsize::new(0),
            released: Mutex::new(false),
            changed: Condvar::new(),
        });
        struct ReleaseOnDrop(Arc<BlockingPlatform>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                *self.0.released.lock().unwrap() = true;
                self.0.changed.notify_all();
            }
        }
        let _release_on_drop = ReleaseOnDrop(platform.clone());
        let app = Application {
            path: "/Applications/Fixture App.app".into(),
            bundle_id: Some("test.fixture-app".into()),
            display_name: "Fixture App".into(),
            unlocalized_name: None,
            executable_name: Some("Fixture App".into()),
            icon_path: None,
        };
        let provider =
            crate::providers::apps::ApplicationProvider::new(vec![app], platform.clone());
        struct NoIcons;
        impl IconResolver for NoIcons {
            fn resolve(
                &self,
                _: &std::path::Path,
            ) -> anyhow::Result<Option<ApplicationIconPixels>> {
                Ok(None)
            }
        }
        let service = application_service(
            provider,
            crate::core::ProviderConfig::default(),
            Arc::new(HistoryStore::in_memory().unwrap()),
            Arc::new(NoIcons),
        )
        .unwrap();
        let server = FixtureService::with_service(service.clone());
        let executable = server.dir.path().join("owned-frontend");
        std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let router = crate::service::FrontendRouter::new(
            crate::protocol::FrontendKind::Gpui,
            executable,
            server.socket(),
        )
        .unwrap();
        service.attach_frontend(router.clone()).unwrap();
        let window = cx.update(|cx| {
            open_service_launcher(
                &server.socket(),
                LauncherOptions {
                    width: 680.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.hide_window = false;
                    launcher.show(window, cx);
                    launcher.replace_query("Fixture App".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });

        macro_rules! wait_for {
            ($condition:expr) => {{
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    cx.update(|cx| {
                        window
                            .update(cx, |launcher, _, cx| launcher.poll_service(cx))
                            .unwrap()
                    });
                    if cx.read(|cx| {
                        let launcher = window.read(cx).unwrap();
                        ($condition)(launcher)
                    }) {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "GPUI service/action event timed out"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }};
        }
        wait_for!(|launcher: &Launcher| {
            !launcher.state.searching
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.title == "Fixture App")
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.title == "Fixture App")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    let open = launcher
                        .actions
                        .iter()
                        .find(|entry| entry.action.id.0 == "open")
                        .unwrap()
                        .action
                        .clone();
                    launcher.activate(item, open, cx);
                })
                .unwrap()
        });

        let entered_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut released = platform.released.lock().unwrap();
        while platform.entered.load(Ordering::SeqCst) < 1 {
            let remaining = entered_deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "first activation did not reach fake platform"
            );
            let (next, timeout) = platform.changed.wait_timeout(released, remaining).unwrap();
            released = next;
            assert!(
                !timeout.timed_out(),
                "first activation remained blocked before entry"
            );
        }
        drop(released);

        // Presentation uses its own connection and must work while the action
        // RPC is blocked. Hiding/canceling the view does not cancel the mutation.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| launcher.hide(cx))
                .unwrap()
        });
        router.present().unwrap();
        poll_service_until(
            cx,
            &window,
            "presentation during a blocked mutation",
            |launcher| launcher.state.screen == Some(Screen::Search),
        );
        assert!(!*platform.released.lock().unwrap());
        assert_eq!(platform.entered.load(Ordering::SeqCst), 1);

        // The mutation is accepted and blocked in the fake platform. Do not poll its outcome.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.replace_query("Fixture".into(), cx);
                    launcher.start_search(cx);
                })
                .unwrap()
        });
        {
            let mut released = platform.released.lock().unwrap();
            *released = true;
            platform.changed.notify_all();
        }
        wait_for!(|launcher: &Launcher| {
            !launcher.state.searching
                && launcher.state.query == "Fixture"
                && launcher
                    .state
                    .items
                    .iter()
                    .any(|item| item.title == "Fixture App")
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(
                platform.entered.load(Ordering::SeqCst),
                1,
                "the accepted action runs once"
            );
            assert_eq!(
                launcher.state.screen,
                Some(Screen::Search),
                "stale Close must not hide the newer view"
            );
            assert!(
                launcher.error.is_none(),
                "old action result must not leak into the newer query"
            );
            assert!(
                launcher.service.as_ref().unwrap().search_request.is_some(),
                "new view remains actionable"
            );
            assert!(
                launcher
                    .service
                    .as_ref()
                    .unwrap()
                    .authorized_actions
                    .values()
                    .any(|actions| actions.iter().any(|action| action.id.0 == "open"))
            );
        });

        *platform.released.lock().unwrap() = false;
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    let item = launcher
                        .state
                        .items
                        .iter()
                        .find(|item| item.title == "Fixture App")
                        .unwrap()
                        .clone();
                    launcher
                        .state
                        .selection
                        .reconcile(std::slice::from_ref(&item));
                    launcher.refresh_actions();
                    let open = launcher
                        .actions
                        .iter()
                        .find(|entry| entry.action.id.0 == "open")
                        .unwrap()
                        .action
                        .clone();
                    launcher.activate(item, open, cx);
                })
                .unwrap()
        });
        let entered_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut released = platform.released.lock().unwrap();
        while platform.entered.load(Ordering::SeqCst) < 2 {
            let remaining = entered_deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "second activation did not reach fake platform"
            );
            let (next, timeout) = platform.changed.wait_timeout(released, remaining).unwrap();
            released = next;
            assert!(
                !timeout.timed_out(),
                "second activation remained blocked before entry"
            );
        }
        drop(released);

        // The accepted activation blocks the actor, so these deterministically fill
        // its bounded queue without relying on IPC scheduling timing.
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    let service = launcher.service.as_mut().unwrap();
                    for _ in 0..16 {
                        assert!(service.search("Fixture App".into()).1.is_ok());
                    }
                    assert!(service.search("overflow".into()).1.is_err());
                    launcher.hide_window = false;
                    launcher.hide(cx);
                })
                .unwrap()
        });
        // Cancel was rejected, but still advanced the actor's request watermark.
        {
            let mut released = platform.released.lock().unwrap();
            *released = true;
            platform.changed.notify_all();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| launcher.show(window, cx))
                .unwrap()
        });
        wait_for!(|launcher: &Launcher| {
            !launcher.state.searching && launcher.state.screen == Some(Screen::Search)
        });
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(platform.entered.load(Ordering::SeqCst), 2);
            assert_eq!(
                launcher.state.generation,
                launcher.service.as_ref().unwrap().search_request.unwrap(),
                "reopened search uses the request ID after the rejected Cancel watermark"
            );
            assert!(
                launcher.state.items.iter().any(|item| item.id.0 == "apps"),
                "reopened service search must receive home results"
            );
            assert!(launcher.error.is_none());
        });
    }

    #[test]
    fn stale_service_action_outcomes_cannot_change_the_current_view() {
        assert!(!service_action_is_current(None, 4));
        assert!(!service_action_is_current(Some(5), 4));
        assert!(service_action_is_current(Some(4), 4));
    }

    #[gpui::test]
    fn service_escape_from_actions_returns_to_actions_before_home(cx: &mut TestAppContext) {
        let server = FixtureService::start();
        let window = cx.update(|cx| {
            open_service_launcher(
                &server.socket(),
                LauncherOptions {
                    width: 680.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.service.as_mut().unwrap().provider_scope = true;
                    launcher.state.screen = Some(Screen::Actions);
                    launcher.state.query.clear();
                    launcher.on_escape(&Escape, window, cx);
                    assert_eq!(launcher.state.screen, Some(Screen::Search));
                    assert!(launcher.service.as_ref().unwrap().provider_scope);
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn cmd_p_invalidates_old_activation_before_returning_home(cx: &mut TestAppContext) {
        let server = FixtureService::start();
        let window = cx.update(|cx| {
            open_service_launcher(
                &server.socket(),
                LauncherOptions {
                    width: 680.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.service.as_mut().unwrap().provider_scope = true;
                    launcher.activation_in_flight = Some(77);
                    launcher.state.screen = Some(Screen::Actions);
                    launcher.output = Some(("old".into(), "output".into()));
                    launcher.on_provider_picker(&ProviderPicker, window, cx);
                    assert_eq!(launcher.activation_in_flight, None);
                    assert_eq!(launcher.state.screen, Some(Screen::Search));
                    assert!(launcher.output.is_none());
                    assert!(launcher.state.query.is_empty());
                    assert!(!launcher.service.as_ref().unwrap().provider_scope);
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn service_frontend_reports_missing_daemon_without_embedded_fallback(cx: &mut TestAppContext) {
        let socket =
            std::env::temp_dir().join(format!("maccer-no-daemon-{}.sock", std::process::id()));
        let window = cx.update(|cx| {
            open_service_launcher(
                &socket,
                LauncherOptions {
                    width: 680.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.hide_window = false;
                    launcher.show(window, cx);
                })
                .unwrap()
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            cx.update(|cx| {
                window
                    .update(cx, |launcher, _, cx| launcher.poll_service(cx))
                    .unwrap()
            });
            if cx.read(|cx| window.read(cx).unwrap().error.is_some()) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing-service error timeout"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert!(launcher.coordinator.is_none());
            assert!(
                launcher.error.as_deref().unwrap().contains("No such file")
                    || launcher.error.as_deref().unwrap().contains("connect")
            );
        });
    }

    #[gpui::test]
    fn preview_and_result_resizes_keep_the_launcher_top_anchored(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, _cx| {
                    let display = window.pointer_display().unwrap().bounds();
                    let center_x = display.center().x;
                    let expected_top = centered_bounds(display, 680., WINDOW_H).origin.y;
                    launcher.state.screen = Some(Screen::Search);
                    for (count, preview) in [
                        (0, false),
                        (1, true),
                        (8, true),
                        (3, false),
                        (50, true),
                        (0, false),
                    ] {
                        launcher.state.items = (0..count)
                            .map(|i| Item {
                                id: ItemId(i.to_string()),
                                provider: ProviderId("files".into()),
                                title: "Result".into(),
                                subtitle: None,
                                keywords: vec![],
                                icon: None,
                                score: 0.,
                                payload: serde_json::Value::Null,
                            })
                            .collect();
                        launcher.preview_key = preview.then(|| ("files".into(), "image".into(), 0));
                        launcher.resize_window(window);
                        let bounds = window.bounds();
                        assert_eq!(
                            bounds.origin.y, expected_top,
                            "top edge stays fixed when preview={preview}, results={count}"
                        );
                        assert_eq!(
                            bounds.center().x,
                            center_x,
                            "horizontal centre stays fixed when preview={preview}, results={count}"
                        );
                        assert_eq!(bounds.size.width, px(if preview { 960. } else { 680. }));
                        assert_eq!(bounds.size.height, px(WINDOW_H));
                    }
                    launcher.state.screen = Some(Screen::Output);
                    launcher.resize_window(window);
                    assert_eq!(window.bounds().origin.y, expected_top);
                    assert_eq!(window.bounds().size.height, px(WINDOW_H));
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn suggestions_fill_the_container_without_clipping(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        let view = window.root(cx).unwrap();
        for count in [1, 3, 8] {
            cx.update(|cx| {
                window
                    .update(cx, |launcher, window, _| {
                        launcher.options.width = 480.;
                        launcher.state.screen = Some(Screen::Search);
                        launcher.state.items = (0..count)
                            .map(|i| Item {
                                id: ItemId(i.to_string()),
                                provider: ProviderId("apps".into()),
                                title:
                                    "Alacritty Terminal — Résumé gypj with a long application name"
                                        .into(),
                                subtitle: Some("Application — gypj".into()),
                                keywords: vec![],
                                icon: (i == 0).then(|| {
                                    crate::core::IconDescriptor::Png(Arc::from(
                                        include_bytes!("../../tests/fixtures/pixel.png").as_slice(),
                                    ))
                                }),
                                score: 0.,
                                payload: serde_json::Value::Null,
                            })
                            .collect();
                        launcher.state.selection.reconcile(&launcher.state.items);
                        launcher.resize_window(window);
                    })
                    .unwrap()
            });
            let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
            let mut visual = VisualTestContext::from_window(*window, cx);
            visual.simulate_resize(bounds.size);
            visual.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(bounds.size.height),
                ),
                |_, _| view.clone().into_any_element(),
            );
            let container = visual.debug_bounds("launcher-container").unwrap();
            let first = visual.debug_bounds("suggestion-0").unwrap();
            let icon = visual
                .debug_bounds("suggestion-icon-0")
                .expect("application icon slot");
            assert!(
                (f32::from(icon.size.width) - f32::from(px(ICON))).abs() <= 1.
                    && (f32::from(icon.size.height) - f32::from(px(ICON))).abs() <= 1.
            );
            assert!(icon.top() >= first.top() && icon.bottom() <= first.bottom());
            let title = visual.debug_bounds("suggestion-title-0").unwrap();
            assert!((title.left() - icon.right() - px(6.)).abs() <= px(1.));
            if count > 1 {
                let fallback = visual
                    .debug_bounds("suggestion-icon-1")
                    .expect("missing icon fallback");
                assert_eq!(fallback.size, icon.size);
            }
            assert!(
                (container.size.height - bounds.size.height).abs() <= px(1.),
                "container should fill window: {container:?}, window: {bounds:?}"
            );
            assert!(
                (first.size.width - (container.size.width - px(16.))).abs() <= px(1.),
                "suggestions should fill width with 8px margins: {first:?}, {container:?}"
            );
            let last = Box::leak(format!("suggestion-{}", count - 1).into_boxed_str());
            let last = visual.debug_bounds(last).unwrap();
            assert!((last.size.height - px(ROW_H)).abs() <= px(1.));
            assert!(
                last.bottom() <= container.bottom() - px(FOOTER_H),
                "footer must not clip suggestions"
            );
            for (selector, min_height) in [("suggestion-title-0", 18.), ("suggestion-type-0", 14.)]
            {
                let text = visual.debug_bounds(selector).unwrap();
                assert!(
                    text.size.height >= px(min_height),
                    "line box must fit the glyphs: {text:?}"
                );
                assert!(
                    text.top() >= first.top() + px(2.) && text.bottom() <= first.bottom() - px(2.),
                    "title/type must fit inside the row without clipping: {text:?}, {first:?}"
                );
            }
        }
    }

    fn app_bundle_item(id: &str, path: &std::path::Path) -> Item {
        Item {
            id: ItemId(id.into()),
            provider: ProviderId("apps".into()),
            title: id.into(),
            subtitle: None,
            keywords: vec![],
            icon: Some(crate::core::IconDescriptor::ApplicationBundle(
                path.to_path_buf(),
            )),
            score: 0.,
            payload: serde_json::Value::Null,
        }
    }

    fn icon_image() -> Arc<gpui::RenderImage> {
        crate::ui::preview_image::PreparedPreview::new(Preview::Pixels {
            bgra: vec![0, 0, 255, 255],
            width: 1,
            height: 1,
        })
        .unwrap()
        .image
        .unwrap()
    }

    /// Records paste backend calls without touching the system clipboard or
    /// synthesizing keystrokes.
    #[derive(Default)]
    struct FakePaste {
        frontmost: std::sync::Mutex<Option<i32>>,
        prepared: std::sync::Mutex<Vec<(String, i32)>>,
        sent: std::sync::Mutex<Vec<i32>>,
        prepare_error: std::sync::Mutex<Option<String>>,
        send_error: std::sync::Mutex<Option<String>>,
    }

    impl FakePaste {
        fn backend(self: &Arc<Self>) -> PasteBackend {
            let frontmost = self.clone();
            let prepare = self.clone();
            let send = self.clone();
            PasteBackend {
                frontmost: Arc::new(move || *frontmost.frontmost.lock().unwrap()),
                prepare: Arc::new(move |text: &str, pid: i32| {
                    if let Some(error) = prepare.prepare_error.lock().unwrap().clone() {
                        anyhow::bail!(error);
                    }
                    prepare
                        .prepared
                        .lock()
                        .unwrap()
                        .push((text.to_string(), pid));
                    Ok(())
                }),
                send: Arc::new(move |pid: i32| {
                    if let Some(error) = send.send_error.lock().unwrap().clone() {
                        anyhow::bail!(error);
                    }
                    send.sent.lock().unwrap().push(pid);
                    Ok(())
                }),
            }
        }
    }

    #[gpui::test]
    fn refresh_search_outcome_returns_to_results_and_clears_transient_state(
        cx: &mut TestAppContext,
    ) {
        let window = test_window(cx, ProviderRegistry::new());
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.state.screen = Some(Screen::Output);
                    launcher.output = Some(("Command".into(), "text".into()));
                    launcher.action_item =
                        Some(app_bundle_item("x", std::path::Path::new("/x.app")));
                    launcher.preview_key = Some(("apps".into(), "x".into(), 0));
                    launcher.error = Some("stale".into());
                    launcher.apply_action_outcome(ActionOutcome::RefreshSearch, cx);
                    assert_eq!(launcher.state.screen, Some(Screen::Search));
                    assert!(launcher.output.is_none());
                    assert!(launcher.action_item.is_none());
                    assert!(launcher.preview_key.is_none());
                    assert!(launcher.error.is_none());
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn paste_target_capture_ignores_self_and_keeps_the_existing_target(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        let fake = Arc::new(FakePaste::default());
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    launcher.paste_backend = Some(fake.backend());
                    launcher.state.screen = None;
                    launcher.paste_target = None;

                    // The launcher's own pid is not a valid paste target.
                    *fake.frontmost.lock().unwrap() = Some(std::process::id() as i32);
                    launcher.capture_paste_target();
                    assert!(launcher.paste_target.is_none());

                    // Another application is captured.
                    *fake.frontmost.lock().unwrap() = Some(4242);
                    launcher.capture_paste_target();
                    assert_eq!(launcher.paste_target, Some(4242));

                    // While already shown, an existing target is never replaced.
                    launcher.state.screen = Some(Screen::Search);
                    *fake.frontmost.lock().unwrap() = Some(9999);
                    launcher.capture_paste_target();
                    assert_eq!(launcher.paste_target, Some(4242));

                    // A later self/empty reading keeps the last external target.
                    launcher.state.screen = None;
                    *fake.frontmost.lock().unwrap() = Some(std::process::id() as i32);
                    launcher.capture_paste_target();
                    assert_eq!(launcher.paste_target, Some(4242));
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn paste_permission_failure_keeps_results_visible_and_sends_no_keystroke(
        cx: &mut TestAppContext,
    ) {
        let window = test_window(cx, ProviderRegistry::new());
        let fake = Arc::new(FakePaste::default());
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.paste_backend = Some(fake.backend());
                    launcher.state.screen = Some(Screen::Search);
                    launcher.paste_target = Some(4242);
                    *fake.prepare_error.lock().unwrap() =
                        Some("accessibility permission required".into());
                    launcher.apply_action_outcome(ActionOutcome::PasteText("secret".into()), cx);
                    // The launcher stays open so the failure is visible, and no
                    // Command-V is queued.
                    assert_eq!(launcher.state.screen, Some(Screen::Search));
                    assert!(launcher.paste_cancellation.is_none());
                    assert!(
                        launcher
                            .error
                            .as_deref()
                            .unwrap()
                            .contains("accessibility permission required")
                    );
                    assert!(fake.prepared.lock().unwrap().is_empty());
                    assert!(fake.sent.lock().unwrap().is_empty());
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn paste_outcome_hides_copies_and_sends_command_v_after_the_delay(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        let fake = Arc::new(FakePaste::default());
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.paste_backend = Some(fake.backend());
                    launcher.state.screen = Some(Screen::Search);
                    launcher.paste_target = Some(4242);
                    launcher.apply_action_outcome(ActionOutcome::PasteText("hello 🦀".into()), cx);
                    // The launcher hides immediately and no keystroke is sent yet.
                    assert_eq!(launcher.state.screen, None);
                    assert!(launcher.paste_cancellation.is_some());
                    assert_eq!(
                        *fake.prepared.lock().unwrap(),
                        vec![("hello 🦀".to_string(), 4242)]
                    );
                    assert!(fake.sent.lock().unwrap().is_empty());
                })
                .unwrap()
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(PASTE_DELAY_MS));
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    assert_eq!(*fake.sent.lock().unwrap(), vec![4242]);
                    assert!(launcher.paste_cancellation.is_none());
                    assert!(launcher.error.is_none());
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn failed_delayed_paste_remains_visible_after_reopen_and_search(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        let fake = Arc::new(FakePaste::default());
        *fake.send_error.lock().unwrap() = Some("target lost focus".into());
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.paste_backend = Some(fake.backend());
                    launcher.paste_target = Some(4242);
                    launcher.state.screen = Some(Screen::Search);
                    launcher.apply_action_outcome(ActionOutcome::PasteText("safe".into()), cx);
                })
                .unwrap()
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(PASTE_DELAY_MS));
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| launcher.show(window, cx))
                .unwrap()
        });
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    assert!(
                        launcher
                            .visible_error()
                            .unwrap()
                            .contains("target lost focus")
                    );
                    assert!(fake.sent.lock().unwrap().is_empty());
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn pending_paste_is_cancelled_when_the_launcher_reopens_or_the_query_changes(
        cx: &mut TestAppContext,
    ) {
        for reopen in [false, true] {
            let window = test_window(cx, ProviderRegistry::new());
            let fake = Arc::new(FakePaste::default());
            cx.update(|cx| {
                window
                    .update(cx, |launcher, window, cx| {
                        launcher.paste_backend = Some(fake.backend());
                        launcher.state.screen = Some(Screen::Search);
                        launcher.paste_target = Some(4242);
                        launcher.apply_action_outcome(ActionOutcome::PasteText("gone".into()), cx);
                        assert!(launcher.paste_cancellation.is_some());
                        if reopen {
                            launcher.show(window, cx);
                        } else {
                            launcher.replace_query("other".into(), cx);
                        }
                        assert!(
                            launcher.paste_cancellation.is_none(),
                            "reopen={reopen} must cancel the delayed paste"
                        );
                    })
                    .unwrap()
            });
            cx.run_until_parked();
            cx.background_executor
                .advance_clock(std::time::Duration::from_millis(PASTE_DELAY_MS));
            cx.run_until_parked();
            cx.update(|cx| {
                window
                    .update(cx, |_, _, _| {
                        assert!(
                            fake.sent.lock().unwrap().is_empty(),
                            "reopen={reopen} must not send a stale Command-V"
                        );
                    })
                    .unwrap()
            });
        }
    }

    #[gpui::test]
    fn icon_scheduler_fills_four_slots_without_duplicating_a_bundle(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = (0..8)
                        .map(|i| {
                            app_bundle_item(&i.to_string(), &PathBuf::from(format!("/app-{i}.app")))
                        })
                        .collect();
                    launcher
                        .state
                        .items
                        .insert(1, launcher.state.items[0].clone());
                    launcher.schedule_icon_loads(cx);
                    assert_eq!(
                        launcher.icon_loading.len(),
                        4,
                        "visible icons must not wait for one serial load"
                    );
                    launcher.schedule_icon_loads(cx);
                    assert_eq!(
                        launcher.icon_loading.len(),
                        4,
                        "a second call must not duplicate or exceed the active limit"
                    );
                })
                .unwrap();
        });
    }

    #[gpui::test]
    fn icon_candidates_prioritize_viewport_and_skip_cached_failed_and_active(
        cx: &mut TestAppContext,
    ) {
        let window = test_window(cx, ProviderRegistry::new());
        let paths: Vec<_> = (0..8)
            .map(|i| PathBuf::from(format!("/app-{i}.app")))
            .collect();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    launcher.state.items = paths
                        .iter()
                        .enumerate()
                        .map(|(i, path)| app_bundle_item(&i.to_string(), path))
                        .collect();
                    launcher.state.generation = 1;
                    launcher.icon_viewport = Some((1, 4..7));
                    assert_eq!(launcher.next_icon_to_load(), Some(paths[4].clone()));
                    launcher.icon_cache.insert(paths[4].clone(), icon_image());
                    launcher.icon_loading.insert(paths[5].clone());
                    launcher.icon_failed.insert(paths[6].clone());
                    assert_eq!(launcher.next_icon_to_load(), Some(paths[0].clone()));
                    // An old query's scrolled viewport must not reorder new results.
                    launcher.icon_viewport = Some((0, 7..8));
                    assert_eq!(launcher.next_icon_to_load(), Some(paths[0].clone()));
                    // Out-of-bounds ranges are safe after a result-count change.
                    launcher.icon_viewport = Some((1, 100..200));
                    assert_eq!(launcher.next_icon_to_load(), Some(paths[0].clone()));
                })
                .unwrap();
        });
    }

    #[gpui::test]
    fn completion_refills_from_current_results_without_exceeding_global_slots(
        cx: &mut TestAppContext,
    ) {
        let window = test_window(cx, ProviderRegistry::new());
        let paths: Vec<_> = (0..4)
            .map(|i| PathBuf::from(format!("/app-{i}.app")))
            .collect();
        let new_path = PathBuf::from("/new-query.app");
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.state.screen = Some(Screen::Search);
                    launcher.icon_loading.extend(paths.iter().cloned());
                    launcher.state.items = vec![app_bundle_item("new", &new_path)];
                    launcher.schedule_icon_loads(cx);
                    assert_eq!(launcher.icon_loading.len(), MAX_ICON_LOADS);
                    assert!(!launcher.icon_loading.contains(&new_path));
                    // Simulate one old query load completing. The new result takes
                    // its freed slot rather than an old queue of offscreen bundles.
                    launcher.icon_loading.remove(&paths[0]);
                    launcher.icon_cache.insert(paths[0].clone(), icon_image());
                    launcher.schedule_icon_loads(cx);
                    assert_eq!(launcher.icon_loading.len(), MAX_ICON_LOADS);
                    assert!(launcher.icon_loading.contains(&new_path));
                })
                .unwrap();
        });
    }

    #[gpui::test]
    fn hidden_launcher_stops_scheduling_icon_loads(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        let finder = PathBuf::from("/System/Library/CoreServices/Finder.app");
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.state.screen = None;
                    launcher.state.items = vec![app_bundle_item("finder", &finder)];
                    launcher.schedule_icon_loads(cx);
                    assert!(launcher.icon_loading.is_empty());
                    for screen in [Screen::Actions, Screen::Output] {
                        launcher.state.screen = Some(screen);
                        launcher.schedule_icon_loads(cx);
                        assert!(launcher.icon_loading.is_empty());
                    }
                })
                .unwrap()
        });
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn application_bundle_icons_load_and_cache_off_the_search_path(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        let finder = PathBuf::from("/System/Library/CoreServices/Finder.app");
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = vec![app_bundle_item("finder", &finder)];
                    launcher.schedule_icon_loads(cx);
                    assert!(launcher.icon_loading.contains(&finder));
                })
                .unwrap()
        });
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    assert!(launcher.icon_cache.contains_key(&finder));
                    assert!(launcher.icon_loading.is_empty());
                    assert!(!launcher.icon_failed.contains(&finder));
                    let image = launcher.icon_cache.get(&finder).unwrap();
                    assert_eq!(image.frame_count(), 1);
                    assert_eq!(image.as_bytes(0).unwrap().len(), 64 * 64 * 4);
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn compact_empty_and_action_screens_keep_the_fixed_shell(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        let view = window.root(cx).unwrap();
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, _| {
                    // The width override is clamped to the 600 pt minimum.
                    launcher.options.width = 480.;
                    launcher.state.screen = Some(Screen::Search);
                    launcher.error = Some("No results".into());
                    launcher.resize_window(window);
                    assert_eq!(window.bounds().size, size(px(600.), px(WINDOW_H)));
                    launcher.state.screen = Some(Screen::Actions);
                    launcher.actions = (0..12)
                        .map(|index| LauncherAction {
                            item: Item {
                                id: ItemId("row".into()),
                                provider: ProviderId("test".into()),
                                title: "row".into(),
                                subtitle: None,
                                keywords: Vec::new(),
                                icon: None,
                                score: 0.,
                                payload: serde_json::Value::Null,
                            },
                            action: Action {
                                id: ActionId(index.to_string()),
                                title: format!("Action {index}"),
                            },
                        })
                        .collect();
                    launcher.state.action_index = 11;
                    launcher.resize_window(window);
                    assert_eq!(window.bounds().size, size(px(600.), px(WINDOW_H)));
                })
                .unwrap()
        });
        let mut visual = VisualTestContext::from_window(*window, cx);
        visual.simulate_resize(size(px(600.), px(WINDOW_H)));
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(600.)),
                AvailableSpace::Definite(px(WINDOW_H)),
            ),
            |_, _| view.clone().into_any_element(),
        );
        assert!(
            visual.debug_bounds("actions-overlay").is_some(),
            "the actions overlay floats over the list"
        );
        let container = visual.debug_bounds("launcher-container").unwrap();
        let overlay = visual.debug_bounds("actions-overlay").unwrap();
        assert_eq!(overlay.size.width, px(MENU_W));
        assert!(
            (f32::from(container.right() - px(8.) - overlay.right())).abs() < 1.,
            "the overlay ends 8 pt from the window edge: container={container:?} overlay={overlay:?}"
        );
        assert!(
            (f32::from(container.bottom() - px(FOOTER_H + 4.) - overlay.bottom())).abs() < 1.,
            "the overlay sits 4 pt above the footer"
        );
        let selected = visual.debug_bounds("action-11").unwrap();
        assert!(selected.bottom() <= overlay.bottom());
        assert!(selected.top() >= overlay.top());
        assert!(
            visual.debug_bounds("action-0").is_none(),
            "earlier actions scroll out of the seven-row window"
        );
    }

    struct FastPreviewProvider {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        revision: Arc<std::sync::atomic::AtomicU64>,
    }
    impl Provider for FastPreviewProvider {
        fn id(&self) -> ProviderId {
            ProviderId("fast-preview".into())
        }
        fn name(&self) -> &str {
            "Fast preview"
        }
        fn revision(&self) -> u64 {
            self.revision.load(std::sync::atomic::Ordering::Relaxed)
        }
        fn search(&self, _: &SearchQuery, _: &SearchContext) -> Result<Vec<Item>> {
            Ok(vec![])
        }
        fn supports_preview(&self, _: &Item) -> bool {
            true
        }
        fn preview(&self, _: &Item, _: &CancellationToken) -> Result<Option<Preview>> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Some(Preview::Image {
                png: include_bytes!("../../tests/fixtures/pixel.png").to_vec(),
            }))
        }
        fn actions(&self, _: &Item) -> Vec<Action> {
            vec![]
        }
        fn activate(&self, _: &Item, _: &Action) -> Result<ActionOutcome> {
            anyhow::bail!("no test actions")
        }
    }

    #[gpui::test]
    fn fast_previews_do_not_flash_loading_and_stale_timers_do_not_change_selection(
        cx: &mut TestAppContext,
    ) {
        let window = test_window(cx, ProviderRegistry::new());
        let key = ("files".into(), "slow".into(), 0);
        let token = CancellationToken::default();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    // Isolate timer behavior from render's selected-provider lookup.
                    launcher.state.searching = true;
                    launcher.preview_key = Some(key.clone());
                    launcher.watch_preview_loading(key.clone(), token.clone(), cx);
                    assert!(!launcher.preview_loading_visible);
                })
                .unwrap()
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(149));
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    assert!(!launcher.preview_loading_visible)
                })
                .unwrap()
        });
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(1));
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    assert!(
                        launcher.preview_loading_visible,
                        "slow previews still explain loading"
                    );
                    launcher.clear_preview(cx);
                    launcher.preview_key = Some(key.clone());
                    launcher.watch_preview_loading(key.clone(), CancellationToken::default(), cx);
                    launcher.apply_preview(
                        &key,
                        Ok(Some(Preview::Image {
                            png: include_bytes!("../../tests/fixtures/pixel.png").to_vec(),
                        })),
                        cx,
                    );
                })
                .unwrap()
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(150));
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    assert!(
                        !launcher.preview_loading_visible,
                        "ready images must not show a loading label"
                    );
                    launcher.clear_preview(cx);
                    launcher.preview_key = Some(key.clone());
                    let stale = CancellationToken::default();
                    launcher.watch_preview_loading(key, stale.clone(), cx);
                    stale.cancel();
                    launcher.preview_key = Some(("files".into(), "new".into(), 1));
                })
                .unwrap()
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(150));
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    assert!(!launcher.preview_loading_visible)
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn image_preview_starts_without_debounce_and_revisit_is_synchronous(cx: &mut TestAppContext) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let revision = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut registry = ProviderRegistry::new();
        registry
            .register(
                Arc::new(FastPreviewProvider {
                    calls: calls.clone(),
                    revision: revision.clone(),
                }),
                crate::core::ProviderConfig::default(),
            )
            .unwrap();
        let window = test_window(cx, registry);
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    let mut item = app_bundle_item("image", std::path::Path::new("/unused"));
                    item.provider = ProviderId("fast-preview".into());
                    item.icon = None;
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = vec![item];
                    launcher.state.selection.reconcile(&launcher.state.items);
                    launcher.refresh_preview(cx);
                })
                .unwrap()
        });
        // A ready fake decode must complete without advancing the 40ms clock.
        cx.run_until_parked();
        let first = cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
                    launcher
                        .preview_image
                        .clone()
                        .expect("image ready without debounce")
                })
                .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher.clear_preview(cx);
                    launcher.refresh_preview(cx);
                    assert!(Arc::ptr_eq(
                        launcher
                            .preview_image
                            .as_ref()
                            .expect("synchronous cache hit"),
                        &first
                    ));
                    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
                    revision.store(1, std::sync::atomic::Ordering::Relaxed);
                    launcher.refresh_preview(cx);
                    assert!(
                        launcher.preview_image.is_none(),
                        "revision change must miss cache"
                    );
                })
                .unwrap()
        });
        cx.run_until_parked();
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[gpui::test]
    fn stale_preview_does_not_replace_current_selection(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        cx.update(|cx| window.update(cx, |launcher, _, cx| {
            let current = ("files".into(), "new-file".into(), 2);
            launcher.preview_key = Some(current.clone());
            launcher.apply_preview(&("files".into(), "old-file".into(), 1), Ok(Some(Preview::Info("stale".into()))), cx);
            assert!(launcher.preview.is_none());
            launcher.apply_preview(&current, Ok(Some(Preview::Text { text: "current 🦀".into(), truncated: false })), cx);
            assert!(matches!(&launcher.preview, Some(Preview::Text { text, .. }) if text == "current 🦀"));
            let token = CancellationToken::default();
            launcher.preview_cancellation = Some(token.clone());
            launcher.clear_preview(cx);
            assert!(token.is_cancelled() && launcher.preview_key.is_none());
        }).unwrap());
    }
    #[gpui::test]
    fn stalled_preview_reports_delay_without_overwriting_ready_or_newer_previews(
        cx: &mut TestAppContext,
    ) {
        let mut registry = ProviderRegistry::new();
        registry
            .register(
                Arc::new(PreviewDragProvider(Arc::new(
                    std::sync::atomic::AtomicUsize::new(0),
                ))),
                crate::core::ProviderConfig::default(),
            )
            .unwrap();
        let window = test_window(cx, registry);
        let key = ("preview-test".into(), "slow".into(), 0);
        let token = CancellationToken::default();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, cx| {
                    launcher
                        .coordinator
                        .as_ref()
                        .unwrap()
                        .registry
                        .get(&ProviderId("preview-test".into()))
                        .expect("test preview provider");
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = vec![Item {
                        id: ItemId("slow".into()),
                        provider: ProviderId("preview-test".into()),
                        title: "Slow preview".into(),
                        subtitle: None,
                        keywords: vec![],
                        icon: None,
                        score: 0.,
                        payload: serde_json::Value::Null,
                    }];
                    launcher.state.selection.reconcile(&launcher.state.items);
                    launcher.preview_key = Some(key.clone());
                    launcher.preview_cancellation = Some(token.clone());
                    launcher.watch_preview_deadline(key.clone(), token.clone(), cx);
                })
                .unwrap()
        });
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(1999));
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| assert!(launcher.preview.is_none()))
                .unwrap()
        });
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(1));
        cx.run_until_parked();
        cx.update(|cx| window.update(cx, |launcher, _, cx| {
            assert!(!token.is_cancelled(), "valid slow work should still complete and cache");
            assert!(matches!(&launcher.preview, Some(Preview::Info(message)) if message.contains("taking too long")));
            launcher.apply_preview(&key, Ok(Some(Preview::Info("late but valid".into()))), cx);
            assert!(matches!(&launcher.preview, Some(Preview::Info(message)) if message == "late but valid"));
            launcher.clear_preview(cx);
            // A completed preview must not be replaced by its old deadline.
            let ready = CancellationToken::default();
            launcher.preview_key = Some(key.clone());
            launcher.watch_preview_deadline(key.clone(), ready, cx);
            launcher.apply_preview(&key, Ok(Some(Preview::Info("ready".into()))), cx);
        }).unwrap());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        cx.update(|cx| window.update(cx, |launcher, _, cx| {
            assert!(matches!(&launcher.preview, Some(Preview::Info(message)) if message == "ready"));
            launcher.clear_preview(cx);
            // A stale deadline must not cancel a newer request.
            let old = CancellationToken::default();
            launcher.preview_key = Some(key.clone());
            launcher.watch_preview_deadline(key, old, cx);
            launcher.state.items[0].id = ItemId("new".into());
            launcher.state.selection.reconcile(&launcher.state.items);
            launcher.preview_key = Some(("preview-test".into(), "new".into(), 0));
        }).unwrap());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    assert!(launcher.preview.is_none());
                    assert_eq!(launcher.preview_key.as_ref().unwrap().1, "new");
                })
                .unwrap()
        });
    }

    struct PreviewDragProvider(Arc<std::sync::atomic::AtomicUsize>);
    impl Provider for PreviewDragProvider {
        fn id(&self) -> ProviderId {
            ProviderId("preview-test".into())
        }
        fn name(&self) -> &str {
            "Preview test"
        }
        fn supports_preview(&self, _: &Item) -> bool {
            true
        }
        fn supports_drag(&self, _: &Item) -> bool {
            true
        }
        fn begin_drag(&self, _: &Item) -> Result<()> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn search(&self, _: &SearchQuery, _: &SearchContext) -> Result<Vec<Item>> {
            Ok(vec![])
        }
        fn actions(&self, _: &Item) -> Vec<Action> {
            vec![]
        }
        fn activate(&self, _: &Item, _: &Action) -> Result<ActionOutcome> {
            Ok(ActionOutcome::Close)
        }
    }
    #[gpui::test]
    fn file_preview_scrolls_and_drag_starts_once_after_threshold(cx: &mut TestAppContext) {
        let drags = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut registry = ProviderRegistry::new();
        registry
            .register(
                Arc::new(PreviewDragProvider(drags.clone())),
                crate::core::ProviderConfig::default(),
            )
            .unwrap();
        let window = test_window(cx, registry);
        let view = window.root(cx).unwrap();
        let item = Item {
            id: ItemId("fixture".into()),
            provider: ProviderId("preview-test".into()),
            title: "notes.txt".into(),
            subtitle: None,
            keywords: vec![],
            icon: None,
            score: 0.,
            payload: serde_json::Value::Null,
        };
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = vec![item.clone()];
                    launcher.state.selection.reconcile(&launcher.state.items);
                    launcher.preview_key = Some((item.provider.0.clone(), item.id.0.clone(), 0));
                    launcher.preview = Some(Preview::Text {
                        text: "Unicode 🦀 preview line\n".repeat(300),
                        truncated: false,
                    });
                    launcher.drag_start = Some((item, point(px(100.), px(100.))));
                    for x in [101., 110., 120.] {
                        launcher.on_drag_move(
                            &gpui::MouseMoveEvent {
                                position: point(px(x), px(100.)),
                                pressed_button: Some(gpui::MouseButton::Left),
                                ..Default::default()
                            },
                            window,
                            cx,
                        );
                    }
                    assert_eq!(drags.load(std::sync::atomic::Ordering::SeqCst), 1);
                })
                .unwrap()
        });
        let mut visual = VisualTestContext::from_window(*window, cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(px(1040.)),
                    AvailableSpace::Definite(px(400.)),
                ),
                |_, _| view.clone().into_any_element(),
            )
        };
        draw(&mut visual);
        // TestPlatform::resize does not dispatch the native resize callback.
        visual.simulate_resize(size(px(1040.), px(400.)));
        draw(&mut visual);
        assert!(visual.debug_bounds("file-preview").is_some());
        visual.simulate_event(ScrollWheelEvent {
            position: point(px(900.), px(180.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-500.))),
            ..Default::default()
        });
        draw(&mut visual);
        cx.read(|cx| assert!(view.read(cx).preview_scroll.offset().y < px(0.)));
    }
    struct OutputProvider;
    impl Provider for OutputProvider {
        fn id(&self) -> ProviderId {
            ProviderId("output-test".into())
        }
        fn name(&self) -> &str {
            "Output test"
        }
        fn search(&self, _: &SearchQuery, _: &SearchContext) -> Result<Vec<Item>> {
            Ok(vec![])
        }
        fn actions(&self, _: &Item) -> Vec<Action> {
            vec![Action {
                id: ActionId("execute".into()),
                title: "Execute".into(),
            }]
        }
        fn activate(&self, _: &Item, _: &Action) -> Result<ActionOutcome> {
            Ok(ActionOutcome::KeepOpen("unexpected repeat".into()))
        }
    }

    #[gpui::test]
    fn output_screen_scrolls_and_copies_the_actual_text(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        let view = window.root(cx).unwrap();
        let text = (0..120)
            .map(|line| format!("Unicode output 🦀 line {line}\n"))
            .collect::<String>();
        cx.update(|cx| {
            window
                .update(cx, |launcher, _, _| {
                    launcher.state.screen = Some(Screen::Output);
                    launcher.output = Some(("Test output".into(), text.clone()));
                })
                .unwrap()
        });
        let mut visual = VisualTestContext::from_window(*window, cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(px(680.)),
                    AvailableSpace::Definite(px(460.)),
                ),
                |_, _| view.clone().into_any_element(),
            );
        };
        draw(&mut visual);
        visual.dispatch_action(MoveDown);
        draw(&mut visual);
        cx.read(|cx| assert!(view.read(cx).output_scroll.offset().y < px(0.)));
        visual.dispatch_action(CopyOutput);
        assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), text);
    }

    #[gpui::test]
    fn output_confirmation_does_not_repeat_the_hidden_command(cx: &mut TestAppContext) {
        let mut registry = ProviderRegistry::new();
        registry
            .register(
                Arc::new(OutputProvider),
                crate::core::ProviderConfig::default(),
            )
            .unwrap();
        let window = test_window(cx, registry);
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.state.screen = Some(Screen::Output);
                    launcher.state.items = vec![Item {
                        id: ItemId("command".into()),
                        provider: ProviderId("output-test".into()),
                        title: "Command".into(),
                        subtitle: None,
                        keywords: vec![],
                        icon: None,
                        score: 0.0,
                        payload: serde_json::json!({}),
                    }];
                    launcher.state.selection.reconcile(&launcher.state.items);
                    launcher.refresh_actions();
                    launcher.on_confirm(&Confirm, window, cx);
                    assert!(
                        launcher.activation_in_flight.is_none(),
                        "Enter on output must not repeat execution"
                    );
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn pending_query_keeps_window_bounds_and_blocks_old_actions(cx: &mut TestAppContext) {
        let mut registry = ProviderRegistry::new();
        registry
            .register(
                Arc::new(OutputProvider),
                crate::core::ProviderConfig::default(),
            )
            .unwrap();
        let window = test_window(cx, registry);
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.apply_results(
                        0,
                        vec![Item {
                            id: ItemId("old".into()),
                            provider: ProviderId("output-test".into()),
                            title: "Old suggestion".into(),
                            subtitle: None,
                            keywords: vec![],
                            icon: None,
                            score: 0.,
                            payload: serde_json::Value::Null,
                        }],
                    );
                    let mut second = launcher.state.items[0].clone();
                    second.id = ItemId("second".into());
                    launcher.state.items.push(second);
                    launcher.resize_window(window);
                    let before = window.bounds().size;
                    launcher.replace_query("new".into(), cx);
                    launcher.resize_window(window);
                    assert_eq!(window.bounds().size, before);
                    let selection =
                        selected_result_index(&launcher.state.items, &launcher.state.selection);
                    launcher.on_move_down(&MoveDown, window, cx);
                    assert_eq!(
                        selected_result_index(&launcher.state.items, &launcher.state.selection),
                        selection
                    );
                    launcher.on_confirm(&Confirm, window, cx);
                    launcher.on_next_action(&NextAction, window, cx);
                    launcher.on_actions(&OpenActions, window, cx);
                    assert!(launcher.activation_in_flight.is_none());
                    assert_eq!(launcher.state.screen, Some(Screen::Search));
                    assert!(launcher.state.searching);
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn query_edits_and_escape_cancel_long_running_actions(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        for mode in 0..2 {
            let token = CancellationToken::default();
            cx.update(|cx| {
                window
                    .update(cx, |launcher, window, cx| {
                        launcher.activation_cancellation = Some(token.clone());
                        launcher.activation_in_flight = Some(1);
                        launcher.state.screen = Some(Screen::Search);
                        match mode {
                            0 => launcher.replace_query("different query".into(), cx),
                            _ => launcher.on_escape(&Escape, window, cx),
                        }
                        assert!(token.is_cancelled());
                        assert!(launcher.activation_in_flight.is_none());
                    })
                    .unwrap()
            });
        }
    }

    #[gpui::test]
    fn full_launcher_list_supports_wheel_and_keyboard_scrolling_beyond_eight_rows(
        cx: &mut TestAppContext,
    ) {
        let history = Arc::new(HistoryStore::in_memory().unwrap());
        let coordinator = Arc::new(SearchCoordinator::new(
            Arc::new(ProviderRegistry::new()),
            history.clone(),
            50,
        ));
        let window = cx.update(|cx| {
            open_launcher(
                coordinator,
                history,
                LauncherOptions {
                    width: 680.0,
                    max_results: 50,
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        let view = window.root(cx).unwrap();
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = (0..50)
                        .map(|i| Item {
                            id: ItemId(i.to_string()),
                            provider: ProviderId("files".into()),
                            title: format!("report-{i:02}.pdf"),
                            subtitle: None,
                            keywords: vec![],
                            icon: None,
                            score: 0.0,
                            payload: serde_json::json!({}),
                        })
                        .collect();
                    launcher.state.selection.reconcile(&launcher.state.items);
                    window.focus(&launcher.search_input.read(cx).focus_handle(cx));
                })
                .unwrap()
        });
        let scroll = cx.read(|cx| view.read(cx).list_scroll.clone());
        let mut visual = VisualTestContext::from_window(*window, cx);
        let draw = |visual: &mut VisualTestContext| {
            visual.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(px(680.)),
                    AvailableSpace::Definite(px(560.)),
                ),
                |_, _| view.clone().into_any_element(),
            );
        };
        draw(&mut visual);
        visual.simulate_event(ScrollWheelEvent {
            position: point(px(340.), px(200.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-600.))),
            ..Default::default()
        });
        draw(&mut visual);
        assert!(
            scroll.0.borrow().base_handle.offset().y <= px(-384.),
            "wheel must reach beyond the first eight rows"
        );
        cx.read(|cx| {
            let view = view.read(cx);
            let (generation, range) = view.icon_viewport.as_ref().unwrap();
            assert_eq!(*generation, view.state.generation);
            assert!(
                range.start >= 8,
                "icon priority must follow the actual wheel-scrolled viewport"
            );
        });
        for _ in 0..49 {
            visual.dispatch_action(MoveDown);
        }
        draw(&mut visual);
        cx.read(|cx| {
            assert_eq!(
                selected_result_index(&view.read(cx).state.items, &view.read(cx).state.selection),
                Some(49)
            )
        });
        assert!(
            scroll.0.borrow().base_handle.offset().y < px(-1300.),
            "keyboard selection must keep the final row visible"
        );
        cx.read(|cx| {
            assert!(
                view.read(cx)
                    .icon_viewport
                    .as_ref()
                    .unwrap()
                    .1
                    .contains(&49),
                "icon priority must follow keyboard scrolling too"
            );
        });
    }

    fn draw_launcher(
        cx: &mut TestAppContext,
        window: &WindowHandle<Launcher>,
        bounds: Bounds<gpui::Pixels>,
    ) -> VisualTestContext {
        let view = window.root(cx).unwrap();
        let mut visual = VisualTestContext::from_window(**window, cx);
        visual.simulate_resize(bounds.size);
        visual.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::Definite(bounds.size.height),
            ),
            |_, _| view.clone().into_any_element(),
        );
        visual
    }

    fn draw_at_current_bounds(
        cx: &mut TestAppContext,
        window: &WindowHandle<Launcher>,
    ) -> VisualTestContext {
        let bounds = cx.update(|cx| window.update(cx, |_, window, _| window.bounds()).unwrap());
        draw_launcher(cx, window, bounds)
    }

    #[gpui::test]
    fn default_shell_geometry_is_scaled_and_centered(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, _| {
                    launcher.options.width = WINDOW_W;
                    launcher.state.screen = Some(Screen::Search);
                    launcher.resize_window(window);
                    let bounds = window.bounds();
                    assert_eq!(bounds.size, size(px(750.), px(474.)));
                    let display = window.pointer_display().unwrap().bounds();
                    assert_eq!(
                        bounds.origin,
                        centered_bounds(display, WINDOW_W, WINDOW_H).origin
                    );
                    assert_eq!(bounds.center().x, display.center().x);
                    assert_eq!(bounds.center().y, display.center().y);
                })
                .unwrap()
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        let container = visual.debug_bounds("launcher-container").unwrap();
        let header = visual.debug_bounds("launcher-header").unwrap();
        let body = visual.debug_bounds("launcher-body").unwrap();
        let footer = visual.debug_bounds("launcher-footer").unwrap();
        assert!((container.size.width - px(750.)).abs() <= px(1.));
        assert!((container.size.height - px(474.)).abs() <= px(1.));
        let field = visual.debug_bounds("search-field").unwrap();
        assert!((header.size.height - px(50.)).abs() <= px(1.));
        assert!((field.size.height - px(29.)).abs() <= px(1.));
        assert!((field.left() - container.left() - px(12.)).abs() <= px(1.));
        assert!((field.top() - container.top() - px(11.)).abs() <= px(1.));
        assert!((field.size.width - px(726.)).abs() <= px(1.));
        assert!((body.size.height - px(384.)).abs() <= px(1.));
        assert!((footer.size.height - px(40.)).abs() <= px(1.));
        assert_eq!(header.top(), container.top());
        assert!((body.top() - header.bottom()).abs() <= px(1.));
        assert!((footer.top() - body.bottom()).abs() <= px(1.));
        assert!((container.bottom() - footer.bottom()).abs() <= px(1.));
    }

    #[gpui::test]
    fn default_rows_share_a_meta_column_and_never_draw_an_accent_bar(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, _| {
                    launcher.options.width = WINDOW_W;
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = vec![
                        Item {
                            id: ItemId("a".into()),
                            provider: ProviderId("apps".into()),
                            title: "Safari".into(),
                            subtitle: Some("Application".into()),
                            keywords: vec![],
                            icon: None,
                            score: 2.,
                            payload: serde_json::Value::Null,
                        },
                        Item {
                            id: ItemId("b".into()),
                            provider: ProviderId("web".into()),
                            title: "Search with Google".into(),
                            subtitle: Some("Web".into()),
                            keywords: vec![],
                            icon: Some(crate::core::IconDescriptor::Text("↗".into())),
                            score: 1.,
                            payload: serde_json::Value::Null,
                        },
                    ];
                    launcher.state.selection.reconcile(&launcher.state.items);
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        let container = visual.debug_bounds("launcher-container").unwrap();
        let row_a = visual.debug_bounds("suggestion-a").unwrap();
        let row_b = visual.debug_bounds("suggestion-b").unwrap();
        assert!((row_a.size.height - px(34.)).abs() <= px(1.));
        assert!((row_b.size.height - px(34.)).abs() <= px(1.));
        assert!((row_a.top() - px(50.)).abs() <= px(1.));
        assert!((row_a.left() - container.left() - px(8.)).abs() <= px(1.));
        assert!((row_a.size.width - px(734.)).abs() <= px(1.));
        let icon = visual.debug_bounds("suggestion-icon-a").unwrap();
        assert!(
            (f32::from(icon.size.width) - f32::from(px(ICON))).abs() <= 1.
                && (f32::from(icon.size.height) - f32::from(px(ICON))).abs() <= 1.
        );
        assert!((icon.left() - container.left() - px(12.)).abs() <= px(1.));
        let title_a = visual.debug_bounds("suggestion-title-a").unwrap();
        assert!((title_a.left() - container.left() - px(43.5)).abs() <= px(1.));
        let meta_a = visual.debug_bounds("suggestion-type-a").unwrap();
        let meta_b = visual.debug_bounds("suggestion-type-b").unwrap();
        assert_eq!(meta_a.left(), meta_b.left(), "meta column shares one start");
        assert_eq!(meta_a.size.width, meta_b.size.width);
        assert!(title_a.right() <= meta_a.left());
        assert!(
            visual.debug_bounds("selection-accent-a").is_none(),
            "the default selection fill needs no accent bar"
        );
        assert!(
            visual.debug_bounds("selection-accent-b").is_none(),
            "unselected rows carry no accent bar"
        );
    }

    #[gpui::test]
    fn actions_overlay_floats_filters_and_escape_returns_to_results(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.options.width = WINDOW_W;
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = vec![Item {
                        id: ItemId("row".into()),
                        provider: ProviderId("test".into()),
                        title: "Row".into(),
                        subtitle: None,
                        keywords: vec![],
                        icon: None,
                        score: 0.,
                        payload: serde_json::Value::Null,
                    }];
                    launcher.state.selection.reconcile(&launcher.state.items);
                    launcher.on_actions(&OpenActions, window, cx);
                    assert_eq!(launcher.state.screen, Some(Screen::Actions));
                    launcher.actions = (0..10)
                        .map(|index| LauncherAction {
                            item: launcher.state.items[0].clone(),
                            action: Action {
                                id: ActionId(index.to_string()),
                                title: format!("Action {index}"),
                            },
                        })
                        .collect();
                    launcher.state.action_index = 0;
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        let container = visual.debug_bounds("launcher-container").unwrap();
        let footer = visual.debug_bounds("launcher-footer").unwrap();
        let overlay = visual.debug_bounds("actions-overlay").unwrap();
        assert_eq!(overlay.size.width, px(320.));
        assert!((container.right() - overlay.right() - px(8.)).abs() <= px(1.));
        assert!((footer.top() - overlay.bottom() - px(4.)).abs() <= px(1.));
        assert!(visual.debug_bounds("action-0").is_some());
        assert!(visual.debug_bounds("action-6").is_some());
        assert!(visual.debug_bounds("action-7").is_none());
        assert!(
            visual.debug_bounds("suggestion-row").is_some(),
            "results stay visible behind the overlay"
        );

        cx.update(|cx| {
            window
                .update(cx, |launcher, window, _| {
                    launcher.state.action_index = 9;
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        assert!(visual.debug_bounds("action-9").is_some());
        assert!(visual.debug_bounds("action-3").is_some());
        assert!(visual.debug_bounds("action-2").is_none());

        cx.update(|cx| {
            window
                .update(cx, |launcher, window, _| {
                    launcher.actions_query = "Action 4".into();
                    launcher.state.action_index = 4;
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        assert!(visual.debug_bounds("action-4").is_some());
        assert!(visual.debug_bounds("action-0").is_none());
        assert!(visual.debug_bounds("action-9").is_none());

        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.on_escape(&Escape, window, cx);
                    assert_eq!(launcher.state.screen, Some(Screen::Search));
                })
                .unwrap()
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        assert!(visual.debug_bounds("actions-overlay").is_none());
    }

    #[gpui::test]
    fn actions_overlay_search_field_filters_when_typing(cx: &mut TestAppContext) {
        let window = test_window(cx, ProviderRegistry::new());
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.options.width = WINDOW_W;
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = vec![Item {
                        id: ItemId("row".into()),
                        provider: ProviderId("test".into()),
                        title: "Row".into(),
                        subtitle: None,
                        keywords: vec![],
                        icon: None,
                        score: 0.,
                        payload: serde_json::Value::Null,
                    }];
                    launcher.state.selection.reconcile(&launcher.state.items);
                    launcher.on_actions(&OpenActions, window, cx);
                    launcher.actions = (0..10)
                        .map(|index| LauncherAction {
                            item: launcher.state.items[0].clone(),
                            action: Action {
                                id: ActionId(index.to_string()),
                                title: format!("Option {index}"),
                            },
                        })
                        .collect();
                    launcher.state.action_index = 0;
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        assert!(visual.debug_bounds("action-0").is_some());
        visual.simulate_input("9");
        cx.read(|cx| {
            let launcher = window.read(cx).unwrap();
            assert_eq!(launcher.actions_query, "9");
            assert_eq!(launcher.state.action_index, 9);
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        assert!(visual.debug_bounds("action-9").is_some());
        assert!(visual.debug_bounds("action-0").is_none());
    }

    #[gpui::test]
    fn preview_adds_a_280_pane_without_shrinking_the_list(cx: &mut TestAppContext) {
        let calls = Arc::new(AtomicUsize::new(0));
        let revision = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut registry = ProviderRegistry::new();
        registry
            .register(
                Arc::new(FastPreviewProvider { calls, revision }),
                crate::core::ProviderConfig::default(),
            )
            .unwrap();
        let window = test_window(cx, registry);
        cx.update(|cx| {
            window
                .update(cx, |launcher, window, cx| {
                    launcher.options.width = WINDOW_W;
                    launcher.state.screen = Some(Screen::Search);
                    launcher.state.items = (0..2)
                        .map(|index| Item {
                            id: ItemId(index.to_string()),
                            provider: ProviderId("fast-preview".into()),
                            title: format!("report-{index}.pdf"),
                            subtitle: Some("~/Documents".into()),
                            keywords: vec![],
                            icon: None,
                            score: 0.,
                            payload: serde_json::Value::Null,
                        })
                        .collect();
                    launcher.state.selection.reconcile(&launcher.state.items);
                    launcher.refresh_preview(cx);
                    assert!(launcher.preview_key.is_some());
                    launcher.preview = Some(Preview::Text {
                        text: "Preview body".into(),
                        truncated: false,
                    });
                    launcher.resize_window(window);
                })
                .unwrap()
        });
        cx.update(|cx| {
            window
                .update(cx, |_, window, _| {
                    let bounds = window.bounds();
                    assert_eq!(bounds.size, size(px(1030.), px(474.)));
                    let display = window.pointer_display().unwrap().bounds();
                    assert_eq!(
                        bounds.origin.y,
                        centered_bounds(display, WINDOW_W, WINDOW_H).origin.y
                    );
                    assert_eq!(bounds.center().x, display.center().x);
                    assert_eq!(bounds.center().y, display.center().y);
                })
                .unwrap()
        });
        let mut visual = draw_at_current_bounds(cx, &window);
        let container = visual.debug_bounds("launcher-container").unwrap();
        let preview = visual.debug_bounds("file-preview").unwrap();
        let row = visual.debug_bounds("suggestion-0").unwrap();
        assert_eq!(preview.size.width, px(280.));
        assert_eq!((preview.left() - container.left()).round(), px(750.));
        assert!((preview.size.height - px(384.)).abs() <= px(1.));
        assert!((row.size.width - px(734.)).abs() <= px(1.));
        assert_eq!(
            visual.debug_bounds("suggestion-type-0").unwrap().left(),
            visual.debug_bounds("suggestion-type-1").unwrap().left()
        );
        assert_eq!(container.top(), preview.top().min(container.top()));
    }

    #[test]
    fn filmstrip_sizes_follow_the_chrome_arithmetic() {
        assert_eq!(WALLPAPER_STRIP.width(), 984.);
        assert_eq!(WALLPAPER_STRIP.band(), 258.);
        assert_eq!(WALLPAPER_STRIP.window_height(), 348.);
        assert_eq!(THEME_STRIP.width(), 760.);
        assert_eq!(THEME_STRIP.band(), 208.);
        assert_eq!(THEME_STRIP.window_height(), 298.);
        assert_eq!(STRIP_CHROME, 90.);
    }

    #[test]
    fn rex_keybind_strings_translate_to_gpui_keystrokes() {
        assert_eq!(gpui_keybind("cmd+return").as_deref(), Some("cmd-enter"));
        assert_eq!(gpui_keybind("ctrl+a").as_deref(), Some("ctrl-a"));
        assert_eq!(gpui_keybind("cmd+w").as_deref(), Some("cmd-w"));
        assert_eq!(
            gpui_keybind("shift+cmd+return").as_deref(),
            Some("shift-cmd-enter")
        );
        assert_eq!(gpui_keybind("  "), None);
    }

    #[test]
    fn rex_prompt_rows_put_send_first_only_when_text_is_present() {
        let prompt = RexPrompt {
            terminal: crate::rex::Terminal::default(),
            app: "claude".into(),
            place: "eager-moor".into(),
            status: "working".into(),
            selected: 0,
        };
        let empty = rex_prompt_rows(&prompt, "   ");
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].title, "Show claude in Rex");
        assert_eq!(empty[0].symbol, "macwindow");
        assert_eq!(empty[0].meta.as_deref(), Some("working"));
        assert!(matches!(empty[0].action, RexPromptAction::Show));

        let typed = rex_prompt_rows(&prompt, " fix it ");
        assert_eq!(typed.len(), 2);
        assert_eq!(typed[0].title, "Send to claude: fix it");
        assert_eq!(typed[0].symbol, "paperplane");
        assert_eq!(typed[0].meta, None);
        assert!(matches!(typed[0].action, RexPromptAction::Send));
        assert!(matches!(typed[1].action, RexPromptAction::Show));
    }
}
