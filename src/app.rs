//! The one extension point: what Brighella needs to know about the
//! application it drives.
//!
//! Everything the robot can DO (the accessibility bus, clicks and keys,
//! screenshots and picture comparison, stands, the scenario format, reports)
//! lives in this crate. An application gives only facts about itself through
//! [`App`]: the name of its window binary, how to prepare a fresh profile for
//! it, how to read its journals. Every method but [`App::name`] and
//! [`App::window_exe`] has a default that fits an application with no
//! special needs, so a new project starts with a few lines (see
//! [`Generic`]) and grows hooks only when a scenario needs one.
//!
//! A hook is for a FACT about the application (a path, a settings key, its
//! own protocol). A new ability of the robot (a new step, a new kind of
//! stand, a new check) is never a hook: it goes into Brighella itself, so
//! every project gets it at once.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::scenario::{StandConfig, StandDirs};

/// A request the desktop stand sends to the wallpaper daemon it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonRequest {
    /// Find the wallpaper libraries of the stand's HOME.
    LibraryAutoDetect,
    /// Rescan the libraries.
    WallpaperScan,
    /// Show the wallpaper with this source id on every display.
    WallpaperApply(String),
}

/// Where a wallpaper engine the application ships lives (desktop stands).
#[derive(Clone, Debug, Default)]
pub struct WallpaperEngine {
    /// The daemon of the system package, tried before `waywallen` in PATH.
    pub system_daemon: Option<PathBuf>,
    /// Daemons tried after `waywallen` in PATH, in this order (the launcher
    /// of a Flatpak app, per-user before system-wide): the first that is a
    /// file runs.
    pub fallback_daemons: Vec<PathBuf>,
    /// A bundled engine folder; its `plugins/` is passed to the daemon.
    pub engine_dir: Option<PathBuf>,
    /// The application's own display client in `/usr/bin` (the "packaged"
    /// display client, when the system has no `waywallen-x11`).
    pub host_binary: Option<String>,
}

/// A wallpaper host of the application showing a web page: started as
/// `binary args… PAGE` (see [`App::web_page_host`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebPageHost {
    pub binary: PathBuf,
    /// The arguments before the page (`--mode web`).
    pub args: Vec<String>,
}

impl WebPageHost {
    /// The full command line for `page`.
    pub fn argv(&self, page: &str) -> Vec<String> {
        std::iter::once(self.binary.to_string_lossy().into_owned())
            .chain(self.args.iter().cloned())
            .chain(std::iter::once(page.to_string()))
            .collect()
    }
}

/// The facts about one application. See the module documentation.
pub trait App: Sync + Send {
    /// The application's name as a person sees it ("Rexon"): reports,
    /// messages, and the frame name looked for when the pid does not match.
    fn name(&self) -> &str;

    /// The window binary started on the stand and looked for on the bus
    /// (default: this name next to the robot's own binary).
    fn window_exe(&self) -> &str;

    /// The name of the robot binary in usage lines ("brighella").
    fn tool_name(&self) -> &str {
        "brighella"
    }

    /// A short lowercase id: `~/.cache/<id>/a11y` (default output),
    /// `~/.cache/<id>/tessdata`, and `<ID>_` as an older prefix of the
    /// robot's environment variables (`<ID>_UPDATE_GOLDEN`, ...), read after
    /// the `BRIGHELLA_` ones.
    fn id(&self) -> &str {
        "brighella"
    }

    /// Commands a scenario's `[[stand.command]]` may never replace: names
    /// starting with this prefix are the application's own programs.
    fn own_command_prefix(&self) -> Option<&str> {
        None
    }

    /// Placeholders filled in the names and texts of scenario steps, such as
    /// `("{rexon_version}", "0.1.3")`.
    fn placeholders(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Whether `section` may hold `[[stand.store_item]]` entries. An
    /// application without a store catalog refuses them all.
    fn store_section_ok(&self, _section: &str) -> bool {
        false
    }

    /// Prepares the fresh stand profile after Brighella has created its
    /// folders and copied `[[stand.file]]`: the application's settings,
    /// caches, `[[stand.store_item]]`. Each thing done goes into `notes`
    /// (the journal shows them).
    fn seed_profile(
        &self,
        _dirs: &StandDirs,
        _config: &StandConfig,
        _notes: &mut Vec<String>,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Extra environment of the window on a stand (on top of Brighella's own);
    /// a variable the scenario's `[stand] env` sets wins over these.
    fn stand_env(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Helper binaries hidden from the window under `[[stand.privileged]]`,
    /// so it takes the plain `pkexec` path a canned answer can serve.
    fn privilege_helpers(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// The application's wallpaper engine (desktop stands).
    fn wallpaper_engine(&self) -> WallpaperEngine {
        WallpaperEngine::default()
    }

    /// The application's own wallpaper host that shows a web page on the
    /// desktop (`[stand] web_page`). `window` is the window binary of the
    /// run: a host built next to it is the one to use. A missing binary
    /// skips the scenario; `None` — the application has no such host (the
    /// scenario fails).
    fn web_page_host(&self, _window: &Path) -> Option<WebPageHost> {
        None
    }

    /// Where the window writes the output of the wallpaper daemon it starts
    /// itself (`[stand] window = true` on a desktop stand), for `daemon.log`.
    fn window_daemon_log(&self, _dirs: &StandDirs) -> Option<PathBuf> {
        None
    }

    /// The binary encoding of a request to the wallpaper daemon's control
    /// plane; `None`: this application cannot drive a daemon.
    fn daemon_request(&self, _request: &DaemonRequest, _id: u64) -> Option<Vec<u8>> {
        None
    }

    /// The answer to request `id` in a binary frame from the daemon: `None`
    /// for a frame that is not that answer, else the result in words.
    fn daemon_response(&self, _frame: &[u8], _id: u64) -> Option<Result<String, String>> {
        None
    }

    /// `do = "journal"`: the findings in one text area of the window,
    /// judged in `language`, each in words. The default finds nothing.
    fn lint_journal(&self, _language: &str, _text: &str) -> Vec<String> {
        Vec::new()
    }

    /// `do = "own_pictures"`: the files the picture of the card with this
    /// accessible id comes from — its own picture first, then the spares the
    /// application falls back to — under the window's folders `dirs`, whether
    /// they are on disk yet or not. Empty: the application does not know (the
    /// card's picture is not checked against a file, and a card that looks
    /// like another one fails, as nothing tells the source's content from a
    /// defect).
    fn card_picture_sources(&self, _dirs: &StandDirs, _card_id: &str) -> Vec<PathBuf> {
        Vec::new()
    }

    /// `playthrough record` / `replay`: how the application's runtime records
    /// a playthrough of a game in a window and replays it headless (command
    /// lines, the window's name, the keysyms of its keys). `None`: the
    /// application has none; a `--runtime FACTS.toml` then gives them.
    fn playthrough_runtime(&self) -> Option<crate::playthrough::Runtime> {
        None
    }
}

/// An application with no hooks: just a window binary. What the `brighella`
/// binary drives (`--window PATH`).
pub struct Generic {
    pub name: String,
    pub window_exe: String,
}

impl App for Generic {
    fn name(&self) -> &str {
        &self.name
    }
    fn window_exe(&self) -> &str {
        &self.window_exe
    }
}

static APP: OnceLock<Box<dyn App>> = OnceLock::new();

/// Installs the application for this process (the first call wins).
pub fn install(app: Box<dyn App>) {
    let _ = APP.set(app);
}

/// The application of this process: the installed one, else a generic
/// "application" (unit tests of the engine itself).
pub fn app() -> &'static dyn App {
    APP.get_or_init(|| {
        Box::new(Generic {
            name: "application".into(),
            window_exe: "application".into(),
        })
    })
    .as_ref()
}

/// An environment variable of the robot: `BRIGHELLA_<suffix>`, else the
/// application's older `<ID>_<suffix>`.
pub fn env_var(suffix: &str) -> Option<String> {
    std::env::var(format!("BRIGHELLA_{suffix}"))
        .ok()
        .or_else(|| std::env::var(format!("{}_{suffix}", app().id().to_uppercase())).ok())
}
