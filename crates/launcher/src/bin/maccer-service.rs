use anyhow::{Context, Result, bail};
use launcher_agent::service::{Server, Service};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Release);
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut socket = None;
    let mut fixture = false;
    let mut apps = false;
    let mut config = None;
    let mut history = None;
    let mut frontend_kind = None;
    let mut frontend_path = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fixture" => fixture = true,
            "--apps" => apps = true,
            "--socket" => take_path(&mut socket, &mut args, "--socket")?,
            "--config" => take_path(&mut config, &mut args, "--config")?,
            "--history" => take_path(&mut history, &mut args, "--history")?,
            "--frontend" => {
                if frontend_kind
                    .replace(args.next().context("--frontend requires gpui or pill")?)
                    .is_some()
                {
                    bail!("--frontend may only be specified once");
                }
            }
            "--frontend-path" => take_path(&mut frontend_path, &mut args, "--frontend-path")?,
            "--help" | "-h" => {
                println!(
                    "usage: maccer-service (--fixture | --apps) --socket ABSOLUTE_PATH [--config PATH] [--history PATH] [--frontend gpui|pill --frontend-path PATH]\n\nThe socket parent must be an existing private directory. Fixture mode has no native or desktop side effects.\n--apps enables configured applications, the calculator with units and currencies, files, themes, web search, text/image clipboard capture and theme state. --config/--history require --apps.\nOptional --frontend selects the frontend opened by the backend-owned configured global hotkey; --frontend-path is its executable or .app path. Alternatively configure [service.frontend] in config. No frontend or hotkey is enabled unless selected."
                );
                return Ok(());
            }
            _ => bail!("unknown option {arg:?}; use --help"),
        }
    }
    if fixture && apps {
        bail!("cannot combine --fixture and --apps");
    }
    if !fixture && !apps {
        bail!("choose --fixture or --apps explicitly");
    }
    if fixture && (config.is_some() || history.is_some()) {
        bail!("--config and --history are only available with --apps");
    }
    if frontend_kind.is_some() != frontend_path.is_some() {
        bail!("--frontend and --frontend-path must be provided together");
    }
    if fixture && (frontend_kind.is_some() || frontend_path.is_some()) {
        bail!("--frontend and --frontend-path are only available with --apps");
    }
    if !apps && (frontend_kind.is_some() || frontend_path.is_some()) {
        bail!("--frontend and --frontend-path require --apps");
    }
    let socket = socket.context("--socket is required")?;
    let (service, hotkey, frontend, mut clipboard) = if fixture {
        (Service::fixture()?, None, None, None)
    } else {
        live_apps(config, history, frontend_kind, frontend_path, &socket)?
    };
    let server = Server::bind(&socket, service)?;
    // Signal handlers only set an atomic; ordinary code handles sockets and cleanup.
    unsafe {
        if libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t) == libc::SIG_ERR
            || libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t) == libc::SIG_ERR
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    println!(
        "Maccer {} service listening at {}",
        if fixture { "fixture" } else { "application" },
        socket.display()
    );
    if fixture {
        return server.serve_until(&STOP);
    }
    // NativePlatform dispatches activation onto the process main queue. Never block
    // that queue in the socket accept loop, and never initialize AppKit in fixture mode.
    let worker = std::thread::Builder::new()
        .name("maccer-service-socket".into())
        .spawn(move || {
            let result = server.serve_until(&STOP);
            STOP.store(true, Ordering::Release);
            result
        })?;
    if hotkey.is_some() {
        eprintln!("Backend shortcut enabled for the selected frontend");
    }
    let host = launcher_agent::macos::run_service_loop_with(&STOP, move || {
        if let Some(clipboard) = &mut clipboard {
            clipboard.tick();
        }
        if let Some(frontend) = &frontend {
            frontend.maintain();
            if hotkey
                .as_ref()
                .is_some_and(|hotkey| hotkey.try_toggle_requested())
                && let Err(error) = frontend.present()
            {
                eprintln!("maccer could not present configured frontend: {error:#}");
            }
        }
    });
    STOP.store(true, Ordering::Release);
    let socket_result = worker
        .join()
        .map_err(|_| anyhow::anyhow!("socket server panicked"))?;
    host?;
    socket_result
}

fn take_path(
    slot: &mut Option<PathBuf>,
    args: &mut impl Iterator<Item = String>,
    flag: &str,
) -> Result<()> {
    if slot.is_some() {
        bail!("{flag} may only be specified once");
    }
    *slot = Some(PathBuf::from(
        args.next()
            .with_context(|| format!("{flag} requires a path"))?,
    ));
    Ok(())
}

type LiveRuntime = (
    Arc<Service>,
    Option<launcher_agent::macos::GlobalHotkey>,
    Option<Arc<launcher_agent::service::FrontendRouter>>,
    Option<launcher_agent::service::ClipboardMonitor>,
);

#[cfg(target_os = "macos")]
fn live_apps(
    config: Option<PathBuf>,
    history: Option<PathBuf>,
    frontend_kind: Option<String>,
    frontend_path: Option<PathBuf>,
    socket: &std::path::Path,
) -> Result<LiveRuntime> {
    use launcher_agent::config::{Config, FrontendConfig, config_path, history_path};
    use launcher_agent::core::HistoryStore;
    use launcher_agent::macos::{NativePlatform, discover_in};
    use launcher_agent::providers::apps::ApplicationProvider;
    use launcher_agent::service::{
        ApplicationServiceProvider, AssetStore, CalculatorServiceProvider, ClipboardMonitor,
        ClipboardServiceProvider, FilesServiceProvider, NativeIconResolver, RexServiceProvider,
        ServiceProvider, TaildropServiceProvider, ThemeApply, ThemeCatalog, ThemeInstall,
        ThemeServiceProvider, ThemerState, WallpaperApply, WallpaperLocation,
        WallpaperServiceProvider, WebServiceProvider,
    };
    let explicit = config.is_some();
    let config_file = match config {
        Some(path) => path,
        None => config_path(None)?,
    };
    let config = if explicit || config_file.exists() {
        Config::load(&config_file)?
    } else {
        let config = Config::default();
        config.validate()?;
        config
    };
    let selected_frontend = match (frontend_kind, frontend_path) {
        (Some(kind), Some(path)) => Some(FrontendConfig {
            kind,
            path: path.to_string_lossy().into_owned(),
        }),
        (None, None) => config.service.frontend.clone(),
        _ => unreachable!("CLI pairing validated before startup"),
    };
    let (hotkey, frontend) = if let Some(settings) = selected_frontend {
        let kind = match settings.kind.as_str() {
            "gpui" => launcher_agent::protocol::FrontendKind::Gpui,
            "pill" => launcher_agent::protocol::FrontendKind::Pill,
            _ => bail!("service.frontend.kind must be 'gpui' or 'pill'"),
        };
        let path = settings.expanded_path()?;
        let frontend = launcher_agent::service::FrontendRouter::new(kind, path, socket.to_owned())?;
        let hotkey = launcher_agent::macos::GlobalHotkey::new(&config.launcher.hotkey).context(
            "registering backend global shortcut; check [launcher].hotkey and shortcut conflicts",
        )?;
        (Some(hotkey), Some(frontend))
    } else {
        (None, None)
    };
    let history_file = match history {
        Some(path) => path,
        None => history_path()?,
    };
    if !history_file.is_absolute() {
        bail!("usage history path must be absolute");
    }
    if let Some(parent) = history_file.parent() {
        std::fs::create_dir_all(parent).context("creating service history directory")?;
    }
    let history =
        Arc::new(HistoryStore::open(&history_file).context("opening service usage history")?);
    let platform = Arc::new(NativePlatform);
    let provider = if !config.providers.apps.enabled {
        ApplicationProvider::new(Vec::new(), platform.clone())
    } else {
        let roots = config.apps.search_paths()?;
        if config.apps.watch {
            ApplicationProvider::watched(roots, platform.clone())
                .context("starting application catalog watcher")?
        } else {
            ApplicationProvider::new(
                discover_in(&roots).context("scanning installed applications")?,
                platform.clone(),
            )
        }
    };
    // The picker shares the theme catalog: its identities and revision come from
    // the same snapshot, so a wallpaper can never outlive its theme listing.
    // Installing publishes into the same catalog Apply reads from, so the
    // installer reloads it before replying.
    let (theme_catalog, theme_apply, theme_install) = if config.providers.themes.enabled {
        let helper = themer_helper()?;
        let catalog = ThemeCatalog::start(helper.clone());
        (
            Some(catalog.clone()),
            Some(ThemeApply::new(helper.clone())),
            Some(ThemeInstall::with_catalog(helper, catalog)),
        )
    } else {
        (None, None, None)
    };
    // One reader of the active theme, shared by the picker, the wallpaper strip
    // and the service so all three agree on which pack the desktop is wearing.
    let theme_state = ThemerState::watch(theme_directory()?);
    // The scope publishes install and remove as its own options, so the
    // provider needs the same executor the two endpoints run.
    let themes = match (theme_catalog.clone(), theme_apply, theme_install.clone()) {
        (Some(catalog), Some(apply), install) => {
            let provider =
                ThemeServiceProvider::with_apply(catalog, apply).with_theme(theme_state.clone());
            match install {
                Some(install) => provider.with_install(install),
                None => provider,
            }
        }
        _ => ThemeServiceProvider::new(ThemeCatalog::from_palettes(Vec::new())?),
    };
    let assets = AssetStore::new(Arc::new(NativeIconResolver));
    // The calculator answers conversions with the cached ECB table and only
    // fetches it lazily, from search, never on the request path.
    let calculator = if config.providers.calculator.enabled {
        launcher_agent::providers::calculator::CalculatorProvider::with_cached_rates(
            platform.clone(),
            &config.currency,
        )
    } else {
        launcher_agent::providers::calculator::CalculatorProvider::new(platform.clone())
    };
    let wallpapers = if config.providers.wallpapers.enabled {
        let helper = themer_helper()?;
        let catalog = match theme_catalog {
            Some(catalog) => catalog,
            None => ThemeCatalog::from_palettes(Vec::new())?,
        };
        let location = WallpaperLocation::resolve(&helper);
        Some(
            WallpaperServiceProvider::with_apply(
                catalog,
                location,
                assets.clone(),
                WallpaperApply::new(helper),
            )
            .with_theme(theme_state.clone()),
        )
    } else {
        None
    };
    let files = if config.providers.files.enabled {
        let home = dirs::home_dir().context("finding home directory for service file search")?;
        let cache = dirs::cache_dir()
            .context("finding service files cache directory")?
            .join("maccer/files.sqlite3");
        let mut files_config = config.files.fsearch_config(&home)?;
        if let Some(parent) = history_file.parent() {
            files_config.excluded.push(parent.to_path_buf());
        }
        if let Some(parent) = cache.parent() {
            files_config.excluded.push(parent.to_path_buf());
        }
        files_config.legacy_cache = Some(cache);
        let index = launcher_agent::macos::fsearch_index::FsearchIndex::open(files_config)?;
        let provider =
            launcher_agent::providers::files::FileProvider::new(index, platform.clone(), home)
                .with_roots(config.files.expanded_roots()?)
                .with_ignored_previews(config.files.expanded_ignored_previews()?)
                .with_history(history.clone());
        Some(
            Arc::new(FilesServiceProvider::new(provider, assets.clone()))
                as Arc<dyn ServiceProvider>,
        )
    } else {
        None
    };
    let rex = config.extensions.rex.enabled.then(|| {
        let provider = launcher_agent::rex::RexProvider::new(&config, dirs::home_dir());
        let provider_config = provider.handle().settings().provider_config();
        (provider, provider_config)
    });
    let taildrop = if config.extensions.taildrop.enabled {
        let provider = launcher_agent::taildrop::TaildropProvider::new(&config, dirs::home_dir())?;
        let provider_config = provider.provider_config();
        Some((
            Arc::new(TaildropServiceProvider::new(provider)) as Arc<dyn ServiceProvider>,
            provider_config,
        ))
    } else {
        None
    };
    let mut registrations: Vec<(
        Arc<dyn ServiceProvider>,
        launcher_agent::core::ProviderConfig,
    )> = vec![
        (
            Arc::new(ApplicationServiceProvider::new(provider, assets.clone())),
            config.providers.apps,
        ),
        (
            Arc::new(CalculatorServiceProvider::new(calculator)),
            config.providers.calculator,
        ),
        (Arc::new(themes), config.providers.themes),
    ];
    if let Some(files) = files {
        registrations.push((files, config.providers.files));
    }
    if let Some((rex, provider_config)) = rex {
        registrations.push((Arc::new(RexServiceProvider::new(rex)), provider_config));
    }
    if let Some((taildrop, provider_config)) = taildrop {
        registrations.push((taildrop, provider_config));
    }
    if let Some(wallpapers) = wallpapers {
        registrations.push((Arc::new(wallpapers), config.providers.wallpapers));
    }
    if config.providers.web.enabled {
        let web = launcher_agent::providers::web::WebProvider::new(
            platform.clone(),
            config.web.engines,
            config.web.default_engine,
        )?;
        registrations.push((Arc::new(WebServiceProvider::new(web)), config.providers.web));
    }
    let clipboard = if config.providers.clipboard.enabled {
        let provider = Arc::new(
            launcher_agent::providers::clipboard::ClipboardProvider::new(
                platform,
                config.clipboard.max_entries,
            )
            .with_preview_prewarm(true),
        );
        registrations.push((
            Arc::new(ClipboardServiceProvider::with_assets(
                provider.clone(),
                assets.clone(),
            )),
            config.providers.clipboard,
        ));
        Some(ClipboardMonitor::new(provider))
    } else {
        None
    };
    let service = Service::with_state(registrations, history, Some(assets), theme_state)?;
    if let Some(install) = theme_install {
        service.attach_theme_install(install)?;
    }
    if let Some(frontend) = &frontend {
        service.attach_frontend(frontend.clone())?;
    }
    Ok((service, hotkey, frontend, clipboard))
}

#[cfg(target_os = "macos")]
fn themer_helper() -> Result<PathBuf> {
    let user_home = dirs::home_dir().context("finding home for theme catalog helper")?;
    let bin = if let Some(value) = std::env::var_os("MACTHEMER_BIN").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(value);
        path.strip_prefix("~")
            .map(|relative| user_home.join(relative))
            .unwrap_or(path)
    } else {
        std::env::var_os("MACTHEMER_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(user_home)
            .join(".local/bin")
    };
    Ok(bin.join("mac-themer"))
}

/// mac-themer state defaults and current-user overrides from `paths.py`.
#[cfg(target_os = "macos")]
fn theme_directory() -> Result<PathBuf> {
    let user_home = dirs::home_dir().context("finding home for published theme state")?;
    Ok(resolve_theme_directory(
        std::env::var_os("MACTHEMER_STATE"),
        std::env::var_os("MACTHEMER_HOME"),
        user_home,
    ))
}

#[cfg(target_os = "macos")]
fn resolve_theme_directory(
    state: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    user_home: PathBuf,
) -> PathBuf {
    if let Some(value) = state.filter(|value| !value.is_empty()) {
        let path = PathBuf::from(value);
        // mac-themer's _env_path expands the current user's ~, independently
        // of its optional MACTHEMER_HOME override used for the default path.
        return path
            .strip_prefix("~")
            .map(|relative| user_home.join(relative))
            .unwrap_or(path);
    }
    home.filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or(user_home)
        .join(".config")
        .join("macthemer")
}

#[cfg(all(test, target_os = "macos"))]
mod theme_path_tests {
    use super::*;
    #[test]
    fn state_directory_expands_tilde_independently_of_themer_home() {
        assert_eq!(
            resolve_theme_directory(
                Some("~/palette".into()),
                Some("/different".into()),
                "/owned/home".into()
            ),
            PathBuf::from("/owned/home/palette")
        );
        assert_eq!(
            resolve_theme_directory(Some("~".into()), None, "/owned/home".into()),
            PathBuf::from("/owned/home")
        );
    }
    #[test]
    fn empty_override_uses_themer_home_or_user_home() {
        assert_eq!(
            resolve_theme_directory(
                Some("".into()),
                Some("/owned/themer".into()),
                "/owned/home".into()
            ),
            PathBuf::from("/owned/themer/.config/macthemer")
        );
        assert_eq!(
            resolve_theme_directory(None, None, "/owned/home".into()),
            PathBuf::from("/owned/home/.config/macthemer")
        );
        assert_eq!(
            resolve_theme_directory(Some("/owned/state".into()), None, "/owned/home".into()),
            PathBuf::from("/owned/state")
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn live_apps(
    _: Option<PathBuf>,
    _: Option<PathBuf>,
    _: Option<String>,
    _: Option<PathBuf>,
    _: &std::path::Path,
) -> Result<LiveRuntime> {
    bail!("live application service requires macOS")
}
