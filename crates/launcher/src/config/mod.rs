use crate::core::ProviderConfig;
use crate::macos::{NativePlatform, validate_hotkey};
use crate::providers::shell::{CustomCommand, ShellProvider};
use crate::providers::web::{WebEngine, WebProvider};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub launcher: LauncherConfig,
    pub providers: ProvidersConfig,
    pub apps: ApplicationConfig,
    pub web: WebConfig,
    pub files: FileSearchConfig,
    pub shell: ShellConfig,
    pub clipboard: ClipboardConfig,
    pub currency: CurrencyConfig,
    pub service: ServiceConfig,
    pub extensions: ExtensionsConfig,
    pub search: SearchConfig,
    pub keybinds: KeybindsConfig,
    pub appearance: AppearanceConfig,
    pub commands: CommandsConfig,
}

/// Optional launcher extensions. Rex agent rows are opt-in; self-modify
/// settings are independent so the self-modify start path can resolve its own
/// CLI even while the row extension is off.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ExtensionsConfig {
    pub rex: RexExtensionConfig,
    pub raymarch: SelfModifyConfig,
    pub taildrop: TaildropExtensionConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct RexExtensionConfig {
    pub enabled: bool,
    pub agents: Vec<String>,
    pub cli: String,
    pub refresh: f64,
    pub starting_refresh: f64,
    pub in_root: bool,
    pub colors: bool,
}

impl Default for RexExtensionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            agents: [
                "claude",
                "codex",
                "gemini",
                "opencode",
                "aider",
                "amp",
                "cursor-agent",
                "goose",
                "crush",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            cli: String::new(),
            refresh: 2.0,
            starting_refresh: 0.4,
            in_root: true,
            colors: true,
        }
    }
}

impl RexExtensionConfig {
    /// Agent names used by the foreground-program fallback, lowercased.
    pub fn known_agents(&self) -> Vec<String> {
        self.agents.iter().map(|name| name.to_lowercase()).collect()
    }

    /// Seconds between list fetches while agents are visible.
    pub fn clamped_refresh(&self) -> f64 {
        if self.refresh.is_finite() {
            self.refresh.max(0.5)
        } else {
            2.0
        }
    }

    /// Seconds between fetches while a pending self-modify agent is unconfirmed.
    pub fn clamped_starting_refresh(&self) -> f64 {
        if self.starting_refresh.is_finite() {
            self.starting_refresh.max(0.1)
        } else {
            0.4
        }
    }
}

/// `[extensions.taildrop]` Tailscale file sharing settings. Opt-in; defaults
/// keep the daemon untouched until explicitly enabled.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct TaildropExtensionConfig {
    pub enabled: bool,
    pub socket: String,
    pub refresh: f64,
    /// true: devices and incoming files appear in the root search; false: the
    /// `taildrop:files` command opens the extension panel.
    pub in_root: bool,
    /// Where incoming files are saved by the Save action.
    pub receive_dir: String,
}

impl Default for TaildropExtensionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            socket: String::new(),
            refresh: 2.0,
            in_root: true,
            receive_dir: "~/Downloads".into(),
        }
    }
}

impl TaildropExtensionConfig {
    /// Seconds between local API snapshot refreshes while the extension is
    /// searched. Kept bounded below at 0.5 s like the Rex extension.
    pub fn clamped_refresh(&self) -> f64 {
        if self.refresh.is_finite() {
            self.refresh.max(0.5)
        } else {
            2.0
        }
    }

    pub fn socket_path(&self, home: &Path) -> Result<PathBuf> {
        let configured = self.socket.trim();
        if !configured.is_empty() {
            return crate::taildrop::model::expand_path(
                configured,
                home,
                "extensions.taildrop.socket",
            );
        }
        Ok(PathBuf::from("/var/run/tailscaled.socket"))
    }

    pub fn receive_dir_path(&self, home: &Path) -> Result<PathBuf> {
        crate::taildrop::model::expand_path(
            &self.receive_dir,
            home,
            "extensions.taildrop.receive_dir",
        )
    }
}

/// `[extensions.raymarch]` self-modify launch settings.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SelfModifyConfig {
    pub self_modify_rex: String,
    pub self_modify_command: String,
    pub self_modify_model: String,
    pub self_modify_effort: String,
    pub self_modify_permission_mode: String,
    pub self_modify_dir: String,
    pub self_modify_notify: bool,
    pub self_modify_notify_opens_agent: bool,
    pub self_modify_mute: bool,
    pub self_modify_context: String,
}

impl Default for SelfModifyConfig {
    fn default() -> Self {
        Self {
            self_modify_rex: String::new(),
            self_modify_command: "claude".into(),
            self_modify_model: String::new(),
            self_modify_effort: String::new(),
            self_modify_permission_mode: String::new(),
            self_modify_dir: String::new(),
            self_modify_notify: true,
            self_modify_notify_opens_agent: true,
            self_modify_mute: false,
            self_modify_context: String::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    /// With text typed, agent rows follow apps, settings, commands and files.
    pub agents_last: bool,
    /// Right-meta folder shortening limit; zero disables shortening.
    pub agent_folder: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            agents_last: true,
            agent_folder: 12,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct KeybindsConfig {
    pub toggle_agents: Vec<String>,
    pub open_in_app: Vec<String>,
    pub close_agent: Vec<String>,
    pub scroll_up: Vec<String>,
    pub scroll_down: Vec<String>,
}

impl Default for KeybindsConfig {
    fn default() -> Self {
        Self {
            toggle_agents: vec!["ctrl+a".into()],
            open_in_app: vec!["cmd+return".into()],
            close_agent: vec!["cmd+w".into()],
            scroll_up: Vec::new(),
            scroll_down: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub working: String,
    pub self_modify: String,
    pub finished_agent: String,
    pub blocked_agent: String,
    pub terminal_fit: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            working: "#dbbc7f".into(),
            self_modify: "#d699b6".into(),
            finished_agent: "#7fbbb3".into(),
            blocked_agent: "#e67e80".into(),
            terminal_fit: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CommandsConfig {
    pub symbols: BTreeMap<String, String>,
}

impl Default for CommandsConfig {
    fn default() -> Self {
        let mut symbols = BTreeMap::new();
        symbols.insert("rex:agents".into(), "sparkles".into());
        symbols.insert(
            crate::taildrop::model::COMMAND_ID.into(),
            crate::taildrop::model::COMMAND_SYMBOL.into(),
        );
        Self { symbols }
    }
}

impl<'de> Deserialize<'de> for CommandsConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Raw {
            symbols: BTreeMap<String, String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let mut symbols = CommandsConfig::default().symbols;
        symbols.extend(raw.symbols);
        Ok(Self { symbols })
    }
}

/// Currency rates behind the calculator's conversions. The table is cached on
/// disk, so `refresh = false` keeps conversions working from the last copy.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct CurrencyConfig {
    /// Allow the daily ECB reference rates to be fetched when the cached table
    /// is older than `max_age_seconds`.
    pub refresh: bool,
    pub max_age_seconds: u64,
}

impl Default for CurrencyConfig {
    fn default() -> Self {
        Self {
            refresh: true,
            // The ECB publishes once per working day; a 12-hour table is fresh
            // enough to survive a weekend without refetching on every query.
            max_age_seconds: 43_200,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ServiceConfig {
    pub frontend: Option<FrontendConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrontendConfig {
    pub kind: String,
    pub path: String,
}

impl FrontendConfig {
    pub fn expanded_path(&self) -> Result<PathBuf> {
        let path = self.path.trim();
        if path.is_empty() || path.chars().any(char::is_control) || path.contains('\0') {
            bail!("service.frontend.path must be a nonempty path without control characters");
        }
        let home = dirs::home_dir().context("finding home directory for service frontend")?;
        let expanded = if path == "~" {
            home
        } else if let Some(relative) = path.strip_prefix("~/") {
            home.join(relative)
        } else {
            PathBuf::from(path)
        };
        if !expanded.is_absolute()
            || expanded
                .components()
                .any(|component| component == std::path::Component::ParentDir)
        {
            bail!("service.frontend.path must be absolute or start with ~/, without '..'");
        }
        Ok(expanded)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct ClipboardConfig {
    pub max_entries: usize,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self { max_entries: 200 }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    pub commands: Vec<CustomCommand>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub hotkey: String,
    pub width: f32,
    pub max_results: usize,
}

/// Per-provider configuration after partial TOML overrides are merged over
/// each provider's own defaults.
#[derive(Clone, Debug)]
pub struct ProvidersConfig {
    pub apps: ProviderConfig,
    pub calculator: ProviderConfig,
    pub web: ProviderConfig,
    pub files: ProviderConfig,
    pub shell: ProviderConfig,
    pub clipboard: ProviderConfig,
    /// Shared-service read-only theme browsing; ignored by embedded frontends.
    pub themes: ProviderConfig,
    /// Shared-service wallpaper picker; explicit scope only.
    pub wallpapers: ProviderConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub default_engine: String,
    pub engines: Vec<WebEngine>,
    /// Open a web result in the native panel instead of the default browser.
    pub inline_preview: bool,
    /// Start WebKit while a web result is listed, so Enter does not pay
    /// process start-up. Ignored when `inline_preview` is false.
    pub prewarm: bool,
    /// Seconds a hidden page is kept before its document is released. Zero
    /// keeps the document until maccer exits.
    pub idle_release_seconds: u64,
}

/// Application catalog discovery settings. The system application roots are
/// always scanned; `paths` add extra roots that take precedence during
/// duplicate resolution.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct ApplicationConfig {
    pub paths: Vec<String>,
    /// Refresh the catalog after debounced filesystem changes. When false the
    /// catalog is scanned once at startup.
    pub watch: bool,
}
impl Default for ApplicationConfig {
    fn default() -> Self {
        Self {
            paths: vec![],
            watch: true,
        }
    }
}
impl ApplicationConfig {
    /// Configured roots first, then the fixed system roots. Earlier roots win
    /// bundle-identifier and canonical-path conflicts during discovery.
    pub fn search_paths(&self) -> Result<Vec<PathBuf>> {
        let mut roots = if self.paths.is_empty() {
            Vec::new()
        } else {
            expand_roots(&self.paths, "application search")?
        };
        roots.extend(crate::macos::application_search_paths());
        Ok(roots)
    }
}

/// Expand `~`/`~/` prefixes and reject relative, parent-traversing or
/// control-character entries. Shared by the file and application roots so both
/// accept the same path shapes.
fn expand_roots(paths: &[String], label: &str) -> Result<Vec<PathBuf>> {
    let home = dirs::home_dir().with_context(|| format!("finding home directory for {label}"))?;
    paths
        .iter()
        .map(|text| {
            let path = if text == "~" {
                home.clone()
            } else if let Some(relative) = text.strip_prefix("~/") {
                home.join(relative.trim_start_matches('/'))
            } else {
                PathBuf::from(text)
            };
            let traverses_parent = path
                .components()
                .any(|component| component == std::path::Component::ParentDir);
            if !path.is_absolute() || text.chars().any(char::is_control) || traverses_parent {
                bail!(
                    "{label} paths must be absolute or start with ~/, without '..' or control characters"
                );
            }
            Ok(path)
        })
        .collect()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct FileSearchConfig {
    #[serde(alias = "search_dirs")]
    pub roots: Vec<String>,
    pub exclude_paths: Vec<String>,
    pub ignored_dirs: Vec<String>,
    pub ignore_previews: Vec<String>,
    pub watch: bool,
    /// Accepted for old configs; fd indexing no longer uses these tools.
    pub use_zoxide: bool,
    pub use_fzf: bool,
}
impl Default for FileSearchConfig {
    fn default() -> Self {
        Self {
            roots: vec!["~".into()],
            exclude_paths: vec![],
            ignored_dirs: vec![],
            ignore_previews: vec![],
            watch: true,
            use_zoxide: false,
            use_fzf: false,
        }
    }
}
impl FileSearchConfig {
    fn expand(paths: &[String]) -> Result<Vec<PathBuf>> {
        expand_roots(paths, "file search")
    }
    pub fn fd_config(&self) -> Result<crate::macos::fd_index::FdConfig> {
        Ok(crate::macos::fd_index::FdConfig {
            roots: self.expanded_roots()?,
            excluded: self.expanded_excluded_paths()?,
            ignored_dirs: self.ignored_dirs.clone(),
            watch: self.watch,
        })
    }
    /// fsearch indexes the whole disk once; `search_dirs` become per-query
    /// `in:` scopes, `exclude_paths` become crawl skips, and regex
    /// `ignored_dirs` stay result filters because fsearch skips paths, not
    /// regexes. `watch` is accepted but fsearch is always live.
    pub fn fsearch_config(
        &self,
        home: &Path,
    ) -> Result<crate::macos::fsearch_index::FsearchConfig> {
        Ok(crate::macos::fsearch_index::FsearchConfig {
            roots: self.expanded_roots()?,
            excluded: self.expanded_excluded_paths()?,
            ignored_dirs: self.ignored_dirs.clone(),
            home: home.to_path_buf(),
            index_dir: crate::macos::fsearch_index::default_index_dir(home),
            legacy_cache: None,
            watch: self.watch,
        })
    }
    pub fn expanded_ignored_previews(&self) -> Result<Vec<PathBuf>> {
        Self::expand(&self.ignore_previews)
    }
    pub fn expanded_roots(&self) -> Result<Vec<PathBuf>> {
        Self::expand(&self.roots)
    }
    pub fn expanded_excluded_paths(&self) -> Result<Vec<PathBuf>> {
        Self::expand(&self.exclude_paths)
    }
}

/// Optional fields for a provider table. An absent field keeps the
/// per-provider default rather than resetting to `ProviderConfig::default()`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct ProviderOverrides {
    enabled: Option<bool>,
    prefix: Option<String>,
    priority: Option<i32>,
    default_search: Option<bool>,
    max_results: Option<usize>,
}

impl ProviderOverrides {
    fn apply(self, mut base: ProviderConfig) -> ProviderConfig {
        if let Some(enabled) = self.enabled {
            base.enabled = enabled;
        }
        if let Some(prefix) = self.prefix {
            base.prefix = Some(prefix);
        }
        if let Some(priority) = self.priority {
            base.priority = priority;
        }
        if let Some(default_search) = self.default_search {
            base.default_search = default_search;
        }
        if let Some(max_results) = self.max_results {
            base.max_results = max_results;
        }
        base
    }
}

impl<'de> Deserialize<'de> for ProvidersConfig {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Raw {
            apps: ProviderOverrides,
            calculator: ProviderOverrides,
            web: ProviderOverrides,
            files: ProviderOverrides,
            shell: ProviderOverrides,
            clipboard: ProviderOverrides,
            themes: ProviderOverrides,
            wallpapers: ProviderOverrides,
        }
        let raw = Raw::deserialize(deserializer)?;
        let defaults = ProvidersConfig::default();
        Ok(ProvidersConfig {
            apps: raw.apps.apply(defaults.apps),
            calculator: raw.calculator.apply(defaults.calculator),
            web: raw.web.apply(defaults.web),
            files: raw.files.apply(defaults.files),
            shell: raw.shell.apply(defaults.shell),
            clipboard: raw.clipboard.apply(defaults.clipboard),
            themes: raw.themes.apply(defaults.themes),
            wallpapers: raw.wallpapers.apply(defaults.wallpapers),
        })
    }
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            hotkey: "alt-space".into(),
            width: 750.0,
            max_results: 50,
        }
    }
}
impl Default for ProvidersConfig {
    fn default() -> Self {
        Self {
            apps: ProviderConfig {
                enabled: true,
                prefix: Some("/apps".into()),
                priority: 100,
                default_search: true,
                max_results: 10,
            },
            calculator: ProviderConfig {
                enabled: true,
                prefix: Some("=".into()),
                priority: 90,
                // Conversions answer without a prefix, as they do in Raycast and
                // Spotlight; the provider returns no rows for anything else.
                default_search: true,
                max_results: 1,
            },
            files: ProviderConfig {
                enabled: true,
                prefix: Some("/".into()),
                priority: 80,
                default_search: false,
                max_results: 50,
            },
            shell: ProviderConfig {
                enabled: true,
                prefix: Some(">".into()),
                priority: 70,
                default_search: false,
                max_results: 10,
            },
            clipboard: ProviderConfig {
                enabled: true,
                prefix: Some(":".into()),
                priority: 60,
                default_search: false,
                max_results: 50,
            },
            themes: ProviderConfig {
                enabled: true,
                prefix: Some("/themes".into()),
                priority: 50,
                default_search: true,
                max_results: 50,
            },
            wallpapers: ProviderConfig {
                enabled: true,
                prefix: Some("/walls".into()),
                priority: 40,
                // A picker is browsed, never mixed into ordinary search.
                default_search: false,
                max_results: 50,
            },
            web: ProviderConfig {
                enabled: true,
                prefix: Some("?".into()),
                priority: -100,
                default_search: true,
                max_results: 2,
            },
        }
    }
}
impl Default for WebConfig {
    fn default() -> Self {
        Self {
            default_engine: "google".into(),
            engines: WebProvider::default_engines(),
            inline_preview: true,
            prewarm: true,
            idle_release_seconds: 300,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let config: Self = toml::from_str(&contents)
            .with_context(|| format!("parsing config {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> Result<()> {
        validate_hotkey(&self.launcher.hotkey)?;
        if let Some(frontend) = &self.service.frontend {
            if !matches!(frontend.kind.as_str(), "gpui" | "pill") {
                bail!("service.frontend.kind must be 'gpui' or 'pill'");
            }
            frontend.expanded_path()?;
        }
        if !(1..=1000).contains(&self.clipboard.max_entries) {
            bail!("clipboard.max_entries must be between 1 and 1000");
        }
        if !(1..=8).contains(&self.files.roots.len()) {
            bail!("files.roots must contain 1 to 8 search directories");
        }
        if self.files.exclude_paths.len() > 64 {
            bail!("files.exclude_paths supports at most 64 directories");
        }
        self.files.expanded_roots()?;
        self.files.expanded_excluded_paths()?;
        self.files.expanded_ignored_previews()?;
        if self.files.ignored_dirs.len() > 64
            || self.files.ignored_dirs.iter().any(|p| p.len() > 512)
        {
            bail!("files.ignored_dirs supports at most 64 regex patterns of 512 bytes");
        }
        if self.files.ignore_previews.len() > 64 {
            bail!("files.ignore_previews supports at most 64 paths");
        }
        self.files.fd_config()?.validate()?;
        if self.apps.paths.len() > 64 {
            bail!("apps.paths supports at most 64 directories");
        }
        self.apps.search_paths()?;
        if !self.launcher.width.is_finite() || !(400.0..=1200.0).contains(&self.launcher.width) {
            bail!("launcher.width must be between 400 and 1200 points");
        }
        if !(1..=50).contains(&self.launcher.max_results) {
            bail!("launcher.max_results must be between 1 and 50");
        }
        if self.web.idle_release_seconds > 86_400 {
            bail!("web.idle_release_seconds must be at most 86400 (24 hours)");
        }
        if !(3_600..=604_800).contains(&self.currency.max_age_seconds) {
            bail!("currency.max_age_seconds must be between 3600 (1 hour) and 604800 (7 days)");
        }
        let home = dirs::home_dir().context("finding home directory for extension settings")?;
        self.extensions.taildrop.socket_path(&home)?;
        self.extensions.taildrop.receive_dir_path(&home)?;
        let providers = [
            ("apps", &self.providers.apps),
            ("calculator", &self.providers.calculator),
            ("web", &self.providers.web),
            ("files", &self.providers.files),
            ("shell", &self.providers.shell),
            ("clipboard", &self.providers.clipboard),
            ("themes", &self.providers.themes),
            ("wallpapers", &self.providers.wallpapers),
        ];
        for (name, provider) in providers.iter().copied() {
            if !(1..=100).contains(&provider.max_results) {
                bail!("providers.{name}.max_results must be between 1 and 100");
            }
            if let Some(prefix) = provider.prefix.as_deref() {
                if prefix.trim().is_empty() {
                    bail!("providers.{name}.prefix cannot be empty or whitespace");
                }
                if prefix.starts_with(';') {
                    bail!(
                        "providers.{name}.prefix cannot start with ';', which is reserved for the provider picker"
                    );
                }
            }
        }
        let prefixes: Vec<_> = providers
            .iter()
            .filter_map(|(_, provider)| provider.prefix.as_deref())
            .collect();
        for (index, prefix) in prefixes.iter().enumerate() {
            if prefixes[index + 1..].contains(prefix) {
                bail!("provider prefix '{prefix}' is duplicated");
            }
        }
        ShellProvider::new(
            Arc::new(NativePlatform),
            self.shell.commands.clone(),
            dirs::home_dir().context("finding shell working directory")?,
        )
        .map_err(|error| anyhow::anyhow!("invalid shell configuration: {error:#}"))?;
        // Reuse the provider's own constructor so `--check` rejects the same
        // engine problems (missing placeholder, non-HTTP URL, unknown default
        // engine, duplicate IDs) that would fail startup. It performs no I/O.
        WebProvider::new(
            Arc::new(NativePlatform),
            self.web.engines.clone(),
            self.web.default_engine.clone(),
        )
        .map_err(|error| anyhow::anyhow!("invalid web configuration: {error:#}"))?;
        Ok(())
    }
}

pub fn config_path(override_path: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = override_path {
        return Ok(path.to_path_buf());
    }
    let home = dirs::home_dir().context("finding user home directory")?;
    Ok(home.join(".config/maccer/config.toml"))
}
pub fn history_path() -> Result<PathBuf> {
    let base = dirs::data_local_dir().context("finding user data directory")?;
    Ok(base.join("maccer/history.sqlite3"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_preview_defaults_are_inline_prewarmed_and_released_after_five_minutes() {
        let config: Config = toml::from_str("").unwrap();
        assert!(config.web.inline_preview);
        assert!(config.web.prewarm);
        assert_eq!(config.web.idle_release_seconds, 300);

        let parsed: Config = toml::from_str(
            "[web]\ninline_preview = false\nprewarm = false\nidle_release_seconds = 0\n",
        )
        .unwrap();
        assert!(!parsed.web.inline_preview);
        assert!(!parsed.web.prewarm);
        assert_eq!(parsed.web.idle_release_seconds, 0);
        assert_eq!(parsed.web.default_engine, "google");
        assert_eq!(parsed.web.engines, WebProvider::default_engines());
    }

    #[test]
    fn web_preview_idle_release_is_bounded() {
        let mut config: Config = toml::from_str("").unwrap();
        config.web.idle_release_seconds = 86_401;
        assert!(config.validate().is_err());
        config.web.idle_release_seconds = 86_400;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn check_rejects_invalid_custom_commands_before_starting_the_app() {
        let config: Config =
            toml::from_str("[[shell.commands]]\nname = 'empty script'\ncommand = ''\n").unwrap();
        assert!(config.validate().is_err());
        let duplicate: Config = toml::from_str("[[shell.commands]]\nname = 'same'\ncommand = 'true'\n[[shell.commands]]\nname = 'same'\ncommand = 'false'\n").unwrap();
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn shell_partial_overrides_keep_explicit_defaults_and_named_commands() {
        let config: Config = toml::from_str("[providers.shell]\npriority = 60\n[[shell.commands]]\nname = 'Show working directory'\ncommand = 'pwd'\nkeywords = ['cwd']\n").unwrap();
        assert_eq!(config.providers.shell.prefix.as_deref(), Some(">"));
        assert!(!config.providers.shell.default_search);
        assert_eq!(config.providers.shell.max_results, 10);
        assert_eq!(config.shell.commands[0].keywords, ["cwd"]);
        config.validate().unwrap();
    }

    #[test]
    fn files_default_to_prefix_only_search() {
        for config in [
            Config::default(),
            toml::from_str("[providers.files]\npriority = 85\n").unwrap(),
            toml::from_str(include_str!("../../../../config/config.example.toml")).unwrap(),
        ] {
            assert_eq!(config.providers.files.prefix.as_deref(), Some("/"));
            assert!(!config.providers.files.default_search);
        }
    }

    #[test]
    fn default_result_budget_is_larger_than_the_compact_viewport() {
        let config = Config::default();
        assert_eq!(config.launcher.max_results, 50);
        assert_eq!(config.providers.files.max_results, 50);
        let partial: Config = toml::from_str("[providers.files]\npriority = 85\n").unwrap();
        assert_eq!(partial.providers.files.max_results, 50);
        config.validate().unwrap();
    }

    #[test]
    fn repeated_slashes_in_a_tilde_root_do_not_escape_home() {
        assert_eq!(
            FileSearchConfig::expand(&["~//Documents".into()]).unwrap(),
            vec![dirs::home_dir().unwrap().join("Documents")]
        );
    }

    #[test]
    fn elephant_search_dirs_and_ignored_dirs_are_validated() {
        let config: Config = toml::from_str("[files]\nsearch_dirs = ['~/Documents']\nignored_dirs = ['/private/']\nignore_previews = ['~/Documents/Private']\nwatch = false\n").unwrap();
        assert_eq!(config.files.roots, ["~/Documents"]);
        assert!(!config.files.watch);
        config.validate().unwrap();
        let invalid: Config = toml::from_str("[files]\nignored_dirs = ['[']\n").unwrap();
        assert!(invalid.validate().is_err());
    }
    #[test]
    fn fsearch_config_maps_roots_skips_regexes_and_watch() {
        let config: Config = toml::from_str(
            "[files]\nsearch_dirs = ['/tmp/a', '/tmp/b']\nexclude_paths = ['/tmp/c']\nignored_dirs = ['/private/']\nwatch = false\n",
        )
        .unwrap();
        let files = config
            .files
            .fsearch_config(Path::new("/Users/test"))
            .unwrap();
        assert_eq!(
            files.roots,
            [PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert_eq!(files.excluded, [PathBuf::from("/tmp/c")]);
        assert_eq!(files.ignored_dirs, ["/private/"]);
        assert_eq!(
            files.index_dir,
            PathBuf::from("/Users/test/Library/Application Support/FSearch")
        );
        assert!(!files.watch);
    }

    #[test]
    fn optional_file_tools_and_roots_merge_with_defaults() {
        let config: Config = toml::from_str("[files]\nuse_fzf = false\n").unwrap();
        assert_eq!(config.files.roots, vec!["~"]);
        assert!(!config.files.use_fzf);
        assert!(!config.files.use_zoxide);
        assert!(config.files.watch);
        config.validate().unwrap();
        for roots in [vec![], vec!["relative".into()], vec!["~/../other".into()]] {
            let mut config = Config::default();
            config.files.roots = roots;
            assert!(config.validate().is_err());
        }
    }

    #[test]
    fn apps_default_to_watching_with_no_extra_paths() {
        let config = Config::default();
        assert!(config.apps.watch);
        assert!(config.apps.paths.is_empty());
        let roots = config.apps.search_paths().unwrap();
        assert_eq!(roots.first().unwrap(), &PathBuf::from("/Applications"));
        assert_eq!(
            roots.last().unwrap(),
            &PathBuf::from("/System/Library/CoreServices/Finder.app")
        );
    }

    #[test]
    fn app_extra_paths_expand_and_precede_the_system_roots() {
        let config: Config =
            toml::from_str("[apps]\npaths = ['/opt/apps', '~/Extras', '~//Extras2']\n").unwrap();
        assert_eq!(config.apps.paths.len(), 3);
        let roots = config.apps.search_paths().unwrap();
        let home = dirs::home_dir().unwrap();
        assert_eq!(roots[0], PathBuf::from("/opt/apps"));
        assert_eq!(roots[1], home.join("Extras"));
        assert_eq!(roots[2], home.join("Extras2"));
        // System roots still follow the configured ones.
        assert_eq!(roots[3], PathBuf::from("/Applications"));
        assert!(config.apps.watch);
        config.validate().unwrap();
    }

    #[test]
    fn app_watch_can_be_disabled_and_paths_default_to_empty() {
        let config: Config = toml::from_str("[apps]\nwatch = false\n").unwrap();
        assert!(!config.apps.watch);
        assert!(config.apps.paths.is_empty());
        config.validate().unwrap();
    }

    #[test]
    fn app_paths_reject_relative_parent_and_control_entries() {
        for paths in [
            vec!["relative".to_string()],
            vec!["~/../other".to_string()],
            vec!["/tmp/apps\u{7}".to_string()],
        ] {
            let mut config = Config::default();
            config.apps.paths = paths;
            assert!(config.validate().is_err());
        }
    }

    #[test]
    fn app_paths_are_bounded() {
        let mut config = Config::default();
        config.apps.paths = (0..65).map(|i| format!("/tmp/apps{i}")).collect();
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("apps.paths"), "{error}");
    }

    #[test]
    fn example_config_declares_the_apps_table() {
        let example: Config =
            toml::from_str(include_str!("../../../../config/config.example.toml")).unwrap();
        assert!(example.apps.watch);
        assert!(example.apps.paths.is_empty());
        example.validate().unwrap();
    }

    #[test]
    fn taildrop_extension_defaults_merge_partial_tables_and_validate_paths() {
        let defaults = Config::default();
        assert!(!defaults.extensions.taildrop.enabled);
        assert_eq!(defaults.extensions.taildrop.socket, "");
        assert_eq!(defaults.extensions.taildrop.refresh, 2.0);
        assert_eq!(defaults.extensions.taildrop.clamped_refresh(), 2.0);
        assert!(defaults.extensions.taildrop.in_root);
        assert_eq!(defaults.extensions.taildrop.receive_dir, "~/Downloads");
        let home = Path::new("/Users/example");
        assert_eq!(
            defaults.extensions.taildrop.socket_path(home).unwrap(),
            PathBuf::from("/var/run/tailscaled.socket")
        );
        assert_eq!(
            defaults.extensions.taildrop.receive_dir_path(home).unwrap(),
            home.join("Downloads")
        );

        let partial: Config = toml::from_str(
            "[extensions.taildrop]\nenabled = true\nrefresh = 0.01\nin_root = false\nreceive_dir = '~/Inbox/Taildrop'\n",
        )
        .unwrap();
        assert!(partial.extensions.taildrop.enabled);
        assert_eq!(partial.extensions.taildrop.clamped_refresh(), 0.5);
        assert!(!partial.extensions.taildrop.in_root);
        assert_eq!(
            partial.extensions.taildrop.receive_dir_path(home).unwrap(),
            home.join("Inbox/Taildrop")
        );
        partial.validate().unwrap();

        let socket: Config =
            toml::from_str("[extensions.taildrop]\nsocket = '/tmp/tailscaled.sock'\n").unwrap();
        assert_eq!(
            socket.extensions.taildrop.socket_path(home).unwrap(),
            PathBuf::from("/tmp/tailscaled.sock")
        );
        assert!(toml::from_str::<Config>("[extensions.taildrop]\nenabled = 'yes'\n").is_err());
        for bad in [
            "[extensions.taildrop]\nsocket = 'relative.sock'\n",
            "[extensions.taildrop]\nsocket = '/tmp/../secret'\n",
            "[extensions.taildrop]\nreceive_dir = ''\n",
            "[extensions.taildrop]\nreceive_dir = 'relative'\n",
        ] {
            let invalid: Config = toml::from_str(bad).unwrap();
            assert!(invalid.validate().is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn rex_extension_defaults_merge_partial_tables_and_clamp_intervals() {
        let defaults = Config::default();
        assert!(!defaults.extensions.rex.enabled);
        assert_eq!(
            defaults.extensions.rex.agents,
            [
                "claude",
                "codex",
                "gemini",
                "opencode",
                "aider",
                "amp",
                "cursor-agent",
                "goose",
                "crush"
            ]
        );
        assert_eq!(defaults.extensions.rex.cli, "");
        assert_eq!(defaults.extensions.rex.refresh, 2.0);
        assert_eq!(defaults.extensions.rex.starting_refresh, 0.4);
        assert!(defaults.extensions.rex.in_root);
        assert!(defaults.extensions.rex.colors);
        assert_eq!(defaults.extensions.rex.clamped_refresh(), 2.0);
        assert_eq!(defaults.extensions.rex.clamped_starting_refresh(), 0.4);

        let partial: Config = toml::from_str(
            "[extensions.rex]\nenabled = true\nagents = ['Claude', 'Codex']\nrefresh = 0.1\nstarting_refresh = 0.01\n",
        )
        .unwrap();
        assert!(partial.extensions.rex.enabled);
        assert_eq!(partial.extensions.rex.known_agents(), ["claude", "codex"]);
        assert_eq!(partial.extensions.rex.clamped_refresh(), 0.5);
        assert_eq!(partial.extensions.rex.clamped_starting_refresh(), 0.1);
        assert!(partial.extensions.rex.in_root);
        assert!(partial.extensions.rex.colors);
        assert!(toml::from_str::<Config>("[extensions.rex]\nenabled = 'yes'\n").is_err());
        assert!(toml::from_str::<Config>("[extensions.rex]\nagents = 'claude'\n").is_err());

        let off: Config = toml::from_str(
            "[extensions.rex]\nin_root = false\ncolors = false\n[extensions.raymarch]\nself_modify_command = 'codex'\nself_modify_mute = true\n",
        )
        .unwrap();
        assert!(!off.extensions.rex.in_root);
        assert!(!off.extensions.rex.colors);
        assert_eq!(off.extensions.raymarch.self_modify_command, "codex");
        assert!(off.extensions.raymarch.self_modify_mute);
        assert!(off.extensions.raymarch.self_modify_notify);
        assert!(off.extensions.raymarch.self_modify_notify_opens_agent);
    }

    #[test]
    fn search_keybind_appearance_and_command_defaults_parse() {
        let defaults = Config::default();
        assert!(defaults.search.agents_last);
        assert_eq!(defaults.search.agent_folder, 12);
        assert_eq!(defaults.keybinds.toggle_agents, ["ctrl+a"]);
        assert_eq!(defaults.keybinds.open_in_app, ["cmd+return"]);
        assert_eq!(defaults.keybinds.close_agent, ["cmd+w"]);
        assert_eq!(defaults.appearance.working, "#dbbc7f");
        assert_eq!(defaults.appearance.self_modify, "#d699b6");
        assert_eq!(defaults.appearance.finished_agent, "#7fbbb3");
        assert_eq!(defaults.appearance.blocked_agent, "#e67e80");
        assert_eq!(
            defaults
                .commands
                .symbols
                .get("rex:agents")
                .map(String::as_str),
            Some("sparkles")
        );
        assert_eq!(
            defaults
                .commands
                .symbols
                .get("taildrop:files")
                .map(String::as_str),
            Some("arrow.up.arrow.down")
        );

        let parsed: Config = toml::from_str(
            "[search]\nagents_last = false\nagent_folder = 0\n[keybinds]\ntoggle_agents = ['alt+a']\n[appearance]\nworking = '#ffffff'\n[commands.symbols]\n'other:cmd' = 'star'\n",
        )
        .unwrap();
        assert!(!parsed.search.agents_last);
        assert_eq!(parsed.search.agent_folder, 0);
        assert_eq!(parsed.keybinds.toggle_agents, ["alt+a"]);
        assert!(
            parsed
                .keybinds
                .open_in_app
                .contains(&"cmd+return".to_owned())
        );
        assert_eq!(parsed.appearance.working, "#ffffff");
        assert_eq!(parsed.appearance.self_modify, "#d699b6");
        assert_eq!(
            parsed.commands.symbols.get("other:cmd").map(String::as_str),
            Some("star")
        );
        assert_eq!(
            parsed
                .commands
                .symbols
                .get("rex:agents")
                .map(String::as_str),
            Some("sparkles")
        );
    }

    #[test]
    fn compact_width_matches_example_and_partial_configs() {
        assert_eq!(Config::default().launcher.width, 750.);
        let partial: Config = toml::from_str("[providers.apps]\nenabled = true").unwrap();
        assert_eq!(partial.launcher.width, 750.);
        let example: Config =
            toml::from_str(include_str!("../../../../config/config.example.toml")).unwrap();
        assert_eq!(example.launcher.width, 750.);
    }

    #[test]
    fn clipboard_defaults_and_partial_overrides_are_scoped_and_bounded() {
        let defaults = Config::default();
        assert_eq!(defaults.providers.clipboard.prefix.as_deref(), Some(":"));
        assert!(!defaults.providers.clipboard.default_search);
        assert_eq!(defaults.clipboard.max_entries, 200);
        let config: Config = toml::from_str(
            "[providers.clipboard]\nenabled = false\n[clipboard]\nmax_entries = 30\n",
        )
        .unwrap();
        assert!(!config.providers.clipboard.enabled);
        assert_eq!(config.providers.clipboard.prefix.as_deref(), Some(":"));
        assert_eq!(config.clipboard.max_entries, 30);
        config.validate().unwrap();
        for max_entries in [0, 1001] {
            let invalid: Config =
                toml::from_str(&format!("[clipboard]\nmax_entries = {max_entries}\n")).unwrap();
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn calculator_conversions_are_bounded_and_default_to_a_cached_refresh() {
        let defaults = Config::default();
        assert!(defaults.providers.calculator.default_search);
        assert!(defaults.currency.refresh);
        assert_eq!(defaults.currency.max_age_seconds, 43_200);
        defaults.validate().unwrap();
        let offline: Config = toml::from_str(
            "[providers.calculator]\ndefault_search = false\nmax_results = 5\n[currency]\nrefresh = false\nmax_age_seconds = 3600\n",
        )
        .unwrap();
        assert!(!offline.providers.calculator.default_search);
        assert_eq!(offline.providers.calculator.max_results, 5);
        assert!(!offline.currency.refresh);
        offline.validate().unwrap();
        for age in [0, 3_599, 604_801] {
            let invalid: Config =
                toml::from_str(&format!("[currency]\nmax_age_seconds = {age}\n")).unwrap();
            assert!(invalid.validate().is_err(), "{age}");
        }
    }

    #[test]
    fn partial_config_inherits_defaults() {
        let config: Config = toml::from_str("[launcher]\nwidth = 720\n").unwrap();
        assert_eq!(config.launcher.width, 720.0);
        assert_eq!(config.launcher.hotkey, "alt-space");
        assert_eq!(config.providers.apps.prefix.as_deref(), Some("/apps"));
        assert_eq!(config.providers.web.max_results, 2);
        assert_eq!(config.web.engines, WebProvider::default_engines());
        config.validate().unwrap();
    }

    #[test]
    fn shared_theme_provider_defaults_and_overrides_are_validated() {
        let defaults = Config::default();
        assert_eq!(defaults.providers.themes.prefix.as_deref(), Some("/themes"));
        assert!(defaults.providers.themes.enabled && defaults.providers.themes.default_search);
        let configured: Config =
            toml::from_str("[providers.themes]\nenabled = false\nmax_results = 7\n").unwrap();
        assert!(!configured.providers.themes.enabled);
        assert_eq!(configured.providers.themes.max_results, 7);
        assert_eq!(
            configured.providers.themes.prefix,
            defaults.providers.themes.prefix
        );
        configured.validate().unwrap();
        let invalid: Config = toml::from_str("[providers.themes]\nmax_results = 0\n").unwrap();
        assert!(invalid.validate().is_err());
        let duplicate: Config = toml::from_str("[providers.themes]\nprefix = '/apps'\n").unwrap();
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn wallpaper_picker_defaults_to_an_explicit_scope_only() {
        let defaults = Config::default();
        assert_eq!(
            defaults.providers.wallpapers.prefix.as_deref(),
            Some("/walls")
        );
        assert!(defaults.providers.wallpapers.enabled);
        assert!(
            !defaults.providers.wallpapers.default_search,
            "a picker must never join mixed search"
        );
        defaults.validate().unwrap();
        let configured: Config =
            toml::from_str("[providers.wallpapers]\nenabled = false\n").unwrap();
        assert!(!configured.providers.wallpapers.enabled);
        assert_eq!(
            configured.providers.wallpapers.prefix,
            defaults.providers.wallpapers.prefix
        );
        // Sharing a prefix with another provider stays an error.
        let duplicate: Config =
            toml::from_str("[providers.wallpapers]\nprefix = '/themes'\n").unwrap();
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn provider_overrides_keep_per_provider_defaults() {
        let config: Config = toml::from_str(
            r#"
            [providers.apps]
            enabled = false

            [providers.calculator]
            priority = 123

            [providers.web]
            prefix = "!"
            "#,
        )
        .unwrap();

        assert!(!config.providers.apps.enabled);
        assert_eq!(config.providers.apps.prefix.as_deref(), Some("/apps"));
        assert_eq!(config.providers.apps.priority, 100);
        assert!(config.providers.apps.default_search);
        assert_eq!(config.providers.apps.max_results, 10);

        assert!(config.providers.calculator.enabled);
        assert_eq!(config.providers.calculator.priority, 123);
        assert_eq!(config.providers.calculator.prefix.as_deref(), Some("="));
        assert!(config.providers.calculator.default_search);
        assert_eq!(config.providers.calculator.max_results, 1);

        assert!(config.providers.web.enabled);
        assert_eq!(config.providers.web.prefix.as_deref(), Some("!"));
        assert_eq!(config.providers.web.priority, -100);
        assert_eq!(config.providers.web.max_results, 2);
        assert!(config.providers.web.default_search);

        config.validate().unwrap();
    }

    #[test]
    fn web_engines_default_and_override() {
        let config: Config = toml::from_str("[web]\ndefault_engine = \"google\"\n").unwrap();
        assert_eq!(config.web.engines.len(), 2);
        config.validate().unwrap();

        let config: Config = toml::from_str(
            r#"
            [web]
            default_engine = "custom"

            [[web.engines]]
            id = "custom"
            name = "Custom"
            url = "https://example.com/search?q={query}"
            "#,
        )
        .unwrap();
        assert_eq!(config.web.engines.len(), 1);
        assert_eq!(config.web.engines[0].id, "custom");
        config.validate().unwrap();
    }

    #[test]
    fn config_load_matches_toml_parse() {
        let contents = "[providers.calculator]\npriority = 123\n";
        let parsed: Config = toml::from_str(contents).unwrap();

        let path = std::env::temp_dir().join(format!("maccer-config-{}.toml", std::process::id()));
        fs::write(&path, contents).unwrap();
        let loaded = Config::load(&path).unwrap();
        let _ = fs::remove_file(&path);

        assert_eq!(loaded.providers.calculator.priority, 123);
        assert_eq!(
            loaded.providers.calculator.priority,
            parsed.providers.calculator.priority
        );
        assert_eq!(
            loaded.providers.calculator.prefix,
            parsed.providers.calculator.prefix
        );
        assert_eq!(loaded.web.engines, parsed.web.engines);
    }

    #[test]
    fn rejects_invalid_dimensions_and_duplicate_prefixes() {
        let mut config = Config::default();
        config.launcher.width = f32::NAN;
        assert!(config.validate().is_err());
        let mut config = Config::default();
        config.providers.web.prefix = config.providers.apps.prefix.clone();
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("duplicated")
        );
    }

    #[test]
    fn rejects_empty_and_reserved_prefixes() {
        let mut config = Config::default();
        config.providers.web.prefix = Some("   ".into());
        assert!(config.validate().unwrap_err().to_string().contains("empty"));

        let mut config = Config::default();
        config.providers.web.prefix = Some(";custom".into());
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("reserved")
        );

        let mut config = Config::default();
        config.providers.web.prefix = Some(";".into());
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("reserved")
        );
    }

    #[test]
    fn rejects_unknown_default_engine() {
        let mut config = Config::default();
        config.web.default_engine = "missing".into();
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("default web engine"), "{error}");
    }

    #[test]
    fn rejects_invalid_web_engine_url() {
        let mut config = Config::default();
        config.web.engines = vec![WebEngine {
            id: "x".into(),
            name: "X".into(),
            url: "file:///tmp/?q={query}".into(),
        }];
        config.web.default_engine = "x".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn rejects_invalid_hotkey() {
        let mut config = Config::default();
        config.launcher.hotkey = "bogus".into();
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("unsupported")
        );
    }

    #[test]
    fn optional_service_frontend_config_is_validated_and_expands_home() {
        let default = Config::default();
        assert!(default.service.frontend.is_none());
        let gpui: Config =
            toml::from_str("[service.frontend]\nkind='gpui'\npath='~/Applications/maccer'")
                .unwrap();
        gpui.validate().unwrap();
        assert_eq!(
            gpui.service.frontend.unwrap().expanded_path().unwrap(),
            dirs::home_dir().unwrap().join("Applications/maccer")
        );
        for (kind, path) in [
            ("other", "/tmp/app"),
            ("pill", "relative"),
            ("gpui", "/tmp/../app"),
            ("gpui", ""),
        ] {
            let config: Config =
                toml::from_str(&format!("[service.frontend]\nkind={kind:?}\npath={path:?}"))
                    .unwrap();
            assert!(
                config.validate().is_err(),
                "accepted kind={kind:?} path={path:?}"
            );
        }
    }

    #[test]
    fn config_override_is_not_written_or_relocated() {
        let path = PathBuf::from("/tmp/custom-maccer.toml");
        assert_eq!(config_path(Some(&path)).unwrap(), path);
    }
}
