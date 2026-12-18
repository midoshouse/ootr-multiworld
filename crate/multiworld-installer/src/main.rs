#![cfg_attr(not(target_os = "windows"), allow(unused))]

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use {
    std::{
        borrow::Cow,
        cell::RefCell,
        collections::BTreeMap,
        env,
        path::{
            Path,
            PathBuf,
        },
        sync::Arc,
    },
    directories::{
        ProjectDirs,
        UserDirs,
    },
    enum_iterator::all,
    futures::future::{
        self,
        Future,
    },
    iced::{
        Element,
        Length,
        Size,
        Task,
        clipboard,
        widget::*,
        window::{
            self,
            icon,
        },
    },
    if_chain::if_chain,
    ::image::ImageFormat,
    itertools::Itertools as _,
    lazy_regex::regex_is_match,
    open::that as open,
    rfd::AsyncFileDialog,
    semver::Version,
    serde::{
        Deserialize,
        Serialize,
    },
    serenity::utils::MessageBuilder,
    tokio::io,
    url::Url,
    wheel::{
        fs,
        github::Repo,
        io::{
            Annotate as _,
            ResultExt as _,
        },
        io_error_from_reqwest,
        process::AsyncCommandOutputExt as _,
    },
    multiworld::{
        config::Config,
        frontend::Kind as Emulator, //TODO rename to Frontend?
    },
};
#[cfg(target_os = "linux")] use {
    std::{
        io::Cursor,
        os::unix::fs::PermissionsExt as _,
    },
    which::which,
    xdg::BaseDirectories,
    multiworld::fix_bizhawk_permissions,
};
#[cfg(target_os = "windows")] use {
    std::cmp::Ordering::*,
    directories::BaseDirs,
    futures::stream::TryStreamExt as _,
    is_elevated::is_elevated,
    kuchiki::traits::TendrilSink as _,
    mslnk::ShellLink,
    tokio::io::AsyncWriteExt as _,
    tokio_util::io::StreamReader,
    wheel::process::SyncCommandOutputExt as _,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))] const BIZHAWK_PLATFORM_SUFFIX: &str = "-linux-x64.tar.gz";
#[cfg(all(target_os = "windows", target_arch = "x86_64"))] const BIZHAWK_PLATFORM_SUFFIX: &str = "-win-x64.zip";

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)] Config(#[from] multiworld::config::Error),
    #[error(transparent)] GitHub(#[from] wheel::github::Error),
    #[error(transparent)] Icon(#[from] icon::Error),
    #[error(transparent)] IniDe(#[from] serde_ini::de::Error),
    #[error(transparent)] IniSer(#[from] serde_ini::ser::Error),
    #[error(transparent)] Io(#[from] wheel::io::Error),
    #[cfg(target_os = "windows")] #[error(transparent)] Lnk(#[from] mslnk::MSLinkError),
    #[error(transparent)] Process(#[from] wheel::process::Error),
    #[cfg(target_os = "windows")] #[error(transparent)] ProcessStatus(#[from] wheel::process::Error<std::process::ExitStatus>),
    #[error(transparent)] Reqwest(#[from] reqwest::Error),
    #[error(transparent)] Task(#[from] tokio::task::JoinError),
    #[error(transparent)] Url(#[from] url::ParseError),
    #[cfg(target_os = "windows")] #[error(transparent)] Winver(#[from] winver::Error),

    #[error(transparent)] Zip(#[from] async_zip::error::ZipError),
    #[cfg(target_os = "windows")]
    #[error("The installer requires an older version of BizHawk. Install manually at your own risk, or ask Fenhl to release a new version.")]
    BizHawkVersionRegression,
    #[error("tried to copy debug info or open a GitHub issue with no active error")]
    CopyDebugInfo,
    #[error("got zero elements when exactly one was expected")]
    ExactlyOneEmpty,
    #[error("got at least 2 elements when exactly one was expected")]
    ExactlyOneMultiple,
    #[error("latest release does not have a download for this platform")]
    MissingBizHawkAsset,
    #[cfg(target_os = "windows")]
    #[error("desktop folder not found")]
    MissingDesktopDir,
    #[error("user folder not found")]
    MissingHomeDir,
    #[error("no BizHawk releases found")]
    NoBizHawkReleases,
    #[error("non-UTF-8 paths are currently not supported")]
    NonUtf8Path,
    #[cfg(target_os = "windows")]
    #[error("failed to parse Project64 website")]
    ParsePj64Html,
    #[cfg(target_os = "windows")]
    #[error("Project64 version too new, please tell Fenhl that Mido's House Multiworld needs to be updated")]
    Project64TooNew,
    #[error("can't install to the filesystem root")]
    Root,
}

impl Error {
    fn to_markdown(&self) -> String {
        MessageBuilder::default()
            .push_line(format!("error while trying to install Mido's House Multiworld version {}{}:", env!("CARGO_PKG_VERSION"), {
                #[cfg(debug_assertions)] { " (debug)" }
                #[cfg(not(debug_assertions))] { "" }
            }))
            .push_line_safe(self.to_string())
            .push_codeblock_safe(format!("{self:?}"), Some("rust"))
            .build()
    }
}

impl<I: Iterator> From<itertools::ExactlyOneError<I>> for Error {
    fn from(mut e: itertools::ExactlyOneError<I>) -> Self {
        if e.next().is_some() {
            Self::ExactlyOneMultiple
        } else {
            Self::ExactlyOneEmpty
        }
    }
}

#[derive(Debug, Clone)]
enum Project64Error {
    Outdated([u16; 2]),
    Em,
}

#[derive(Debug, Clone)]
enum Message {
    Back,
    BrowseEmulatorPath,
    BrowseMultiworldPath,
    ConfigWriteFailed,
    Continue,
    CopyDebugInfo,
    DevFenhlGitHub,
    DevFenhlWeb,
    DiscordChannel,
    DiscordInvite,
    EmulatorPath(String),
    Error(Arc<Error>),
    Exit,
    InstallMultiworld,
    LocateMultiworld(Option<Emulator>),
    MultiworldInstalled,
    MultiworldPath(String),
    NewIssue,
    OotmmMultiworldGuide,
    Nop,
    PlatformSupport,
    Project64Error(Project64Error),
    SetCreateEmulatorDesktopShortcut(bool),
    SetCreateMultiworldDesktopShortcut(bool),
    SetEmulator(Emulator),
    SetInstallEmulator(bool),
    SetOpenEmulator(bool),
}

fn cmd(future: impl Future<Output = Result<Message, Error>> + Send + 'static) -> Task<Message> {
    Task::future(Box::pin(async move {
        match future.await {
            Ok(msg) => msg,
            Err(e) => Message::Error(Arc::new(e)),
        }
    }))
}

#[derive(Default, Deserialize, Serialize)]
struct Pj64Config {
    #[serde(rename = "Settings", default)]
    settings: Pj64ConfigSettings,
    #[serde(rename = "Debugger", default)]
    debugger: Pj64ConfigDebugger,
    #[serde(flatten)]
    rest: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Default, Deserialize, Serialize)]
struct Pj64ConfigSettings {
    #[serde(rename = "Basic Mode", default)]
    basic_mode: u8,
    #[serde(flatten)]
    rest: BTreeMap<String, String>,
}

#[derive(Default, Deserialize, Serialize)]
struct Pj64ConfigDebugger {
    #[serde(rename = "Debugger", default)]
    debugger: u8,
    #[serde(flatten)]
    rest: BTreeMap<String, String>,
}

enum Page {
    Error(Arc<Error>, bool),
    Elevated,
    SelectEmulator {
        emulator: Option<Emulator>,
        install_emulator: Option<bool>,
        emulator_path: Option<String>,
        multiworld_path: Option<String>,
    },
    EmulatorWarning {
        emulator: Emulator,
        install_emulator: Option<bool>,
        emulator_path: Option<String>,
        multiworld_path: Option<String>,
    },
    LocateEmulator {
        emulator: Emulator,
        install_emulator: bool,
        emulator_path: String,
        multiworld_path: Option<String>,
    },
    AskBizHawkUpdate {
        emulator_path: String,
        multiworld_path: Option<String>,
    },
    Project64Error {
        emulator_path: String,
        multiworld_path: Option<String>,
        kind: Project64Error,
    },
    InstallEmulator {
        update: bool,
        emulator: Emulator,
        emulator_path: String,
        multiworld_path: Option<String>,
    },
    LocateMultiworld {
        emulator: Emulator,
        emulator_path: Option<String>,
        multiworld_path: String,
    },
    InstallMultiworld {
        emulator: Emulator,
        emulator_path: Option<String>,
        multiworld_path: Option<String>,
        config_write_failed: bool,
    },
    AskLaunch {
        emulator: Emulator,
        emulator_path: Option<String>,
        multiworld_path: Option<String>,
    },
}

struct State {
    http_client: reqwest::Client,
    page: Page,
    // Page::LocateMultiworld
    create_multiworld_desktop_shortcut: bool,
    // Page::LocateEmulator
    create_emulator_desktop_shortcut: bool,
    // Page::AskLaunch
    open_emulator: bool,
}

impl State {
    fn new(icon_error: Option<icon::Error>, emulator: Option<Emulator>) -> Self {
        Self {
            http_client: reqwest::Client::builder()
                .user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")))
                .use_rustls_tls()
                .https_only(true)
                .build().expect("failed to build HTTP client"),
            page: if let Some(e) = icon_error {
                Page::Error(Arc::new(e.into()), false)
            } else {
                Page::SelectEmulator {
                    install_emulator: None,
                    emulator_path: None,
                    multiworld_path: None,
                    emulator,
                }
            },
            create_multiworld_desktop_shortcut: true,
            create_emulator_desktop_shortcut: true,
            open_emulator: true,
        }
    }

    fn title(&self) -> String { format!("Mido's House Multiworld Installer") }

    fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Back => self.page = match self.page {
                Page::Error(_, _) | Page::Elevated | Page::SelectEmulator { .. } => unreachable!(),
                Page::EmulatorWarning { emulator, install_emulator, ref emulator_path, ref multiworld_path } => Page::SelectEmulator { emulator: Some(emulator), install_emulator, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() },
                Page::LocateEmulator { emulator, install_emulator, ref emulator_path, ref multiworld_path } => Page::SelectEmulator { emulator: Some(emulator), install_emulator: Some(install_emulator), emulator_path: Some(emulator_path.clone()), multiworld_path: multiworld_path.clone() },
                Page::AskBizHawkUpdate { ref emulator_path, ref multiworld_path } => Page::LocateEmulator { emulator: Emulator::BizHawk, install_emulator: false, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() },
                Page::Project64Error { ref emulator_path, ref multiworld_path, .. } => Page::LocateEmulator { emulator: Emulator::Pj64V3, install_emulator: false, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() },
                Page::InstallEmulator { .. } => unreachable!(),
                Page::LocateMultiworld { emulator, ref emulator_path, ref multiworld_path } => match emulator {
                    Emulator::Dummy => unreachable!(),
                    Emulator::Flashcart => Page::EmulatorWarning { emulator, install_emulator: Some(false), emulator_path: emulator_path.clone(), multiworld_path: Some(multiworld_path.clone()) },
                    Emulator::EverDrive => Page::EmulatorWarning { emulator, install_emulator: Some(false), emulator_path: emulator_path.clone(), multiworld_path: Some(multiworld_path.clone()) },
                    Emulator::BizHawk | Emulator::Pj64V3 | Emulator::Pj64V4 => Page::LocateEmulator { emulator, install_emulator: false, emulator_path: emulator_path.clone().expect("emulator path must be set for this emulator"), multiworld_path: Some(multiworld_path.clone()) },
                },
                Page::InstallMultiworld { emulator, ref emulator_path, ref multiworld_path, .. } | Page::AskLaunch { emulator, ref emulator_path, ref multiworld_path } => match emulator {
                    Emulator::Dummy | Emulator::EverDrive | Emulator::Flashcart => unreachable!(),
                    Emulator::BizHawk | Emulator::Pj64V4 => Page::LocateEmulator { emulator, install_emulator: false, emulator_path: emulator_path.clone().expect("emulator path must be set for BizHawk"), multiworld_path: multiworld_path.clone() },
                    Emulator::Pj64V3 => if let Some(multiworld_path) = multiworld_path.clone() {
                        Page::LocateMultiworld { emulator, emulator_path: emulator_path.clone(), multiworld_path }
                    } else {
                        Page::LocateEmulator { emulator, install_emulator: false, emulator_path: emulator_path.clone().expect("emulator path must be set for Project64"), multiworld_path: None }
                    },
                },
            },
            Message::BrowseEmulatorPath => if let Page::LocateEmulator { emulator, install_emulator, ref emulator_path, .. } = self.page {
                let current_path = emulator_path.clone();
                return cmd(async move {
                    Ok(if let Some(emulator_dir) = AsyncFileDialog::new().set_title(match (emulator, install_emulator) {
                        (Emulator::Dummy | Emulator::EverDrive | Emulator::Flashcart, _) => unreachable!(),
                        (Emulator::BizHawk, false) => "Select BizHawk Folder",
                        (Emulator::BizHawk, true) => "Choose Location for BizHawk Installation",
                        (Emulator::Pj64V3 | Emulator::Pj64V4, false) => "Select Project64 Folder",
                        (Emulator::Pj64V3 | Emulator::Pj64V4, true) => "Choose Location for Project64 Installation",
                    }).set_directory(Path::new(&current_path)).pick_folder().await {
                        Message::EmulatorPath(emulator_dir.path().to_str().ok_or(Error::NonUtf8Path)?.to_owned())
                    } else {
                        Message::Nop
                    })
                })
            },
            Message::BrowseMultiworldPath => if let Page::LocateMultiworld { ref multiworld_path, .. } = self.page {
                let current_path = Path::new(multiworld_path).parent().map(Path::to_owned);
                return cmd(async move {
                    let mut dialog = AsyncFileDialog::new();
                    dialog = dialog.set_title("Choose Location for Multiworld App");
                    if let Some(current_path) = current_path {
                        dialog = dialog.set_directory(&current_path);
                    }
                    dialog = dialog.set_file_name("Mido's House Multiworld.exe");
                    dialog = dialog.add_filter("Windows executable", &["exe"]);
                    Ok(if let Some(multiworld_path) = dialog.save_file().await {
                        Message::MultiworldPath(multiworld_path.path().to_str().ok_or(Error::NonUtf8Path)?.to_owned())
                    } else {
                        Message::Nop
                    })
                })
            },
            Message::ConfigWriteFailed => if let Page::InstallMultiworld { ref mut config_write_failed, .. } = self.page { *config_write_failed = true },
            Message::Continue => match self.page {
                Page::Error(_, _) | Page::Elevated | Page::Project64Error { .. } => unreachable!(),
                Page::SelectEmulator { emulator, install_emulator, ref emulator_path, ref multiworld_path } => {
                    let emulator = emulator.expect("emulator must be selected to continue here");
                    match emulator {
                        Emulator::Flashcart => {
                            self.page = Page::EmulatorWarning { emulator, install_emulator, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() };
                            return Task::none()
                        }
                        Emulator::EverDrive => {
                            self.page = Page::EmulatorWarning { emulator, install_emulator, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() };
                            return Task::none()
                        }
                        #[cfg(target_os = "linux")] Emulator::Pj64V3 | Emulator::Pj64V4 => unreachable!(),
                        #[cfg(target_os = "windows")] Emulator::Pj64V3 | Emulator::Pj64V4 if !is_elevated() => {
                            // Project64 installation and plugin installation both require admin permissions (UAC)
                            //TODO may be skippable depending on where Project64 is installed, only elevate if necessary
                            self.page = Page::Elevated;
                            return cmd(async move {
                                let arg = match emulator {
                                    Emulator::Pj64V3 => "--emulator=pj64v3",
                                    Emulator::Pj64V4 => "--emulator=pj64v4",
                                    _ => unreachable!(),
                                };
                                tokio::task::spawn_blocking(move || Ok::<_, Error>(runas::Command::new(env::current_exe().at_unknown()?).arg(arg).gui(true).status().at_command("runas")?.check("runas")?)).await??;
                                Ok(Message::Exit)
                            })
                        }
                        _ => {}
                    }
                    let emulator_path = emulator_path.clone();
                    let (install_emulator, emulator_path) = match (install_emulator, emulator_path) {
                        (Some(install_emulator), Some(emulator_path)) => (install_emulator, emulator_path),
                        (_, _) => match emulator {
                            Emulator::Dummy | Emulator::EverDrive | Emulator::Flashcart => unreachable!(),
                            Emulator::BizHawk => if let Some(user_dirs) = UserDirs::new() {
                                // check for existing BizHawk install in ~/scoop, ~/bin (where this installer places it by default), and the Downloads folder (where the bizhawk-co-op install script places it)
                                let bizhawk_install_path = user_dirs.home_dir().join("scoop").join("apps").join("bizhawk").join("current");
                                if bizhawk_install_path.exists() {
                                    let Ok(bizhawk_install_path) = bizhawk_install_path.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                    (false, bizhawk_install_path)
                                } else {
                                    let bizhawk_install_path = user_dirs.home_dir().join("bin").join("BizHawk");
                                    if bizhawk_install_path.exists() {
                                        let Ok(bizhawk_install_path) = bizhawk_install_path.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                        (false, bizhawk_install_path)
                                    } else if let Some(default_bizhawk_dir) = user_dirs.download_dir()
                                        .and_then(|downloads| downloads.read_dir().ok())
                                        .into_iter()
                                        .flatten()
                                        .filter_map(|entry| entry.ok())
                                        .filter(|entry| entry.file_name().to_str().map_or(false, |filename| regex_is_match!(r"^BizHawk-[0-9]+(\.[0-9]+){2,3}$", filename)))
                                        .max_by_key(|entry| entry.file_name())
                                        .map(|entry| entry.path())
                                    {
                                        let Ok(default_bizhawk_dir) = default_bizhawk_dir.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                        (false, default_bizhawk_dir)
                                    } else {
                                        let Ok(bizhawk_install_path) = bizhawk_install_path.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                        (true, bizhawk_install_path)
                                    }
                                }
                            } else {
                                (true, String::default())
                            },
                            Emulator::Pj64V3 | Emulator::Pj64V4 => if_chain! {
                                if let Some(user_dirs) = UserDirs::new();
                                let pj64_install_path = user_dirs.home_dir().join("scoop").join("apps").join("project64").join("current");
                                if pj64_install_path.exists();
                                then {
                                    let Ok(pj64_install_path) = pj64_install_path.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                    (true, pj64_install_path)
                                } else {
                                    if_chain! {
                                        if let Some(user_dirs) = UserDirs::new();
                                        let pj64_install_path = user_dirs.home_dir().join("scoop").join("apps").join("project64-dev").join("current");
                                        if pj64_install_path.exists();
                                        then {
                                            let Ok(pj64_install_path) = pj64_install_path.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                            (true, pj64_install_path)
                                        } else {
                                            if let Some(pj64_install_path) = env::var_os("ProgramFiles(x86)").or_else(|| env::var_os("ProgramFiles")).map(|program_files| PathBuf::from(program_files).join("Project64 3.0")) {
                                                let exists = pj64_install_path.exists();
                                                let Ok(pj64_install_path) = pj64_install_path.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                                (!exists, pj64_install_path)
                                            } else {
                                                (true, String::default())
                                            }
                                        }
                                    }
                                }
                            },
                        },
                    };
                    self.page = Page::LocateEmulator { emulator, install_emulator, emulator_path, multiworld_path: multiworld_path.clone() };
                }
                Page::EmulatorWarning { emulator, install_emulator, ref emulator_path, ref multiworld_path } => match emulator {
                    Emulator::EverDrive => return cmd(future::ok(Message::LocateMultiworld(None))),
                    Emulator::Flashcart => return cmd(future::ok(Message::LocateMultiworld(None))),
                    _ => self.page = Page::LocateEmulator { emulator, install_emulator: install_emulator.expect("install_emulator should be evaludated for non-EverDrive"), emulator_path: emulator_path.clone().expect("emulator_path should be evaludated for non-EverDrive"), multiworld_path: multiworld_path.clone() },
                },
                Page::LocateEmulator { emulator, install_emulator, ref emulator_path, ref multiworld_path } => if install_emulator {
                    let emulator_path = emulator_path.clone();
                    self.page = Page::InstallEmulator { update: false, emulator, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() };
                    match emulator {
                        Emulator::Dummy | Emulator::EverDrive | Emulator::Flashcart => unreachable!(),
                        Emulator::BizHawk => {
                            //TODO indicate progress
                            let http_client = self.http_client.clone();
                            let bizhawk_dir = PathBuf::from(emulator_path);
                            return cmd(async move {
                                fs::create_dir_all(&bizhawk_dir).await?;
                                #[cfg(target_os = "linux")] {
                                    if which("apt").is_ok() && which("zenity").is_ok() {
                                        let password_prompt = BaseDirectories::new().place_cache_file("midos-house/password-prompt.sh").at_unknown()?;
                                        fs::write(&password_prompt, include_bytes!("../../../assets/password-prompt.sh")).await?;
                                        let mut perms = fs::metadata(&password_prompt).await?.permissions();
                                        perms.set_mode(0o755);
                                        fs::set_permissions(&password_prompt, perms).await?;
                                        tokio::process::Command::new("sudo")
                                            .arg("--askpass")
                                            .arg("apt")
                                            .arg("update")
                                            .arg("-y")
                                            .env("SUDO_ASKPASS", &password_prompt)
                                            .check("apt update").await?;
                                        tokio::process::Command::new("sudo")
                                            .arg("--askpass")
                                            .arg("apt")
                                            .arg("install")
                                            .arg("-y")
                                            .arg("mono-complete")
                                            .env("SUDO_ASKPASS", password_prompt)
                                            .check("apt install").await?;
                                    } else {
                                        //TODO instructions to install `mono-complete` dependency manually
                                    }
                                }
                                #[cfg(target_os = "windows")] {
                                    // install BizHawk-Prereqs
                                    let release = Repo::new("TASEmulators", "BizHawk-Prereqs").latest_release(&http_client).await?.ok_or(Error::NoBizHawkReleases)?;
                                    let asset = release.assets.into_iter()
                                        .filter(|asset| regex_is_match!(r"^bizhawk_prereqs_v.+\.zip$", &asset.name))
                                        .exactly_one()?;
                                    let response = http_client.get(asset.browser_download_url).send().await?.error_for_status()?.bytes().await?;
                                    let zip_file = async_zip::base::read::mem::ZipFileReader::new(response.into()).await?;
                                    let _ = zip_file.file().entries().iter().exactly_one()?;
                                    {
                                        let mut buf = Vec::default();
                                        zip_file.reader_with_entry(0).await?.read_to_end_checked(&mut buf).await?;
                                        let prereqs = tempfile::Builder::new().prefix("bizhawk_prereqs_").suffix(".exe").tempfile().at_unknown()?;
                                        tokio::fs::File::from_std(prereqs.reopen().at(prereqs.path())?).write_all(&buf).await.at(prereqs.path())?;
                                        let prereqs_path = prereqs.into_temp_path();
                                        runas::Command::new(&prereqs_path).status().at_command("runas")?.check("BizHawk-Prereqs")?; //TODO show message in GUI saying to check the BizHawk-Prereqs GUI
                                    }
                                }
                                // install BizHawk itself
                                let version_str = include!(concat!(env!("OUT_DIR"), "/bizhawk_version.rs")).to_string();
                                let version_str = version_str.trim_end_matches(".0");
                                let release = Repo::new("TASEmulators", "BizHawk").release_by_tag(&http_client, version_str).await?.ok_or(Error::NoBizHawkReleases)?;
                                let asset = release.assets.into_iter()
                                    .filter(|asset| asset.name.ends_with(BIZHAWK_PLATFORM_SUFFIX))
                                    .exactly_one()?;
                                let response = http_client.get(asset.browser_download_url).send().await?.error_for_status()?.bytes().await?;
                                #[cfg(target_os = "linux")] {
                                    let tar_file = async_compression::tokio::bufread::GzipDecoder::new(Cursor::new(Vec::from(response)));
                                    tokio_tar::Archive::new(tar_file).unpack(&bizhawk_dir).await.at(&bizhawk_dir)?;
                                    fix_bizhawk_permissions(bizhawk_dir).await?;
                                }
                                #[cfg(target_os = "windows")] {
                                    let zip_file = async_zip::base::read::mem::ZipFileReader::new(response.into()).await?;
                                    let entries = zip_file.file().entries().iter().enumerate().map(|(idx, entry)| Ok((idx, entry.filename().as_str()?.ends_with('/'), bizhawk_dir.join(entry.filename().as_str()?)))).try_collect::<_, Vec<_>, Error>()?;
                                    for (idx, is_dir, path) in entries {
                                        if is_dir {
                                            fs::create_dir_all(path).await?;
                                        } else {
                                            if let Some(parent) = path.parent() {
                                                fs::create_dir_all(parent).await?;
                                            }
                                            let mut buf = Vec::default();
                                            zip_file.reader_with_entry(idx).await?.read_to_end_checked(&mut buf).await?;
                                            fs::write(path, &buf).await?;
                                        }
                                    }
                                }
                                Ok(Message::LocateMultiworld(None))
                            })
                        }
                        #[cfg(target_os = "linux")] Emulator::Pj64V3 => unreachable!(),
                        #[cfg(target_os = "windows")] Emulator::Pj64V3 => {
                            //TODO indicate progress
                            let http_client = self.http_client.clone();
                            let emulator_path_arg = format!("/DIR={emulator_path}");
                            let create_desktop_shortcut = self.create_emulator_desktop_shortcut;
                            return cmd(async move {
                                let front_page_url = Url::parse("https://www.pj64-emu.com/")?;
                                let front_page = http_client.get(front_page_url.clone())
                                    .send().await?
                                    .error_for_status()?
                                    .text().await?;
                                let download_page_url = front_page_url.join(kuchiki::parse_html().one(front_page)
                                    .select_first("a.download").map_err(|()| Error::ParsePj64Html)?
                                    .attributes.borrow()
                                    .get("href").ok_or(Error::ParsePj64Html)?)?;
                                let download_page = http_client.get(download_page_url.clone())
                                    .send().await?
                                    .error_for_status()?
                                    .text().await?;
                                let download_url = download_page_url.join(kuchiki::parse_html().one(download_page)
                                    .select("a").map_err(|()| Error::ParsePj64Html)?
                                    .filter(|node| node.text_contents() == "Try again")
                                    .exactly_one()?
                                    .attributes.borrow()
                                    .get("href").ok_or(Error::ParsePj64Html)?)?;
                                {
                                    let installer = tempfile::Builder::new().prefix("pj64-installer-").suffix(".exe").tempfile().at_unknown()?;
                                    io::copy_buf(&mut StreamReader::new(http_client.get(download_url).send().await?.error_for_status()?.bytes_stream().map_err(io_error_from_reqwest)), &mut tokio::fs::File::from_std(installer.reopen().at(installer.path())?)).await.at(installer.path())?;
                                    let installer_path = installer.into_temp_path();
                                    let mut installer = tokio::process::Command::new(&installer_path);
                                    installer.arg("/SILENT");
                                    installer.arg(emulator_path_arg);
                                    if !create_desktop_shortcut {
                                        installer.arg("/MERGETASKS=!desktopicon");
                                    }
                                    installer.check("Project64 installer").await?;
                                }
                                Ok(Message::LocateMultiworld(None))
                            })
                        }
                        Emulator::Pj64V4 => unimplemented!(), //TODO
                    }
                } else {
                    let new_emulator = match emulator {
                        Emulator::Dummy | Emulator::EverDrive | Emulator::Flashcart => unreachable!(),
                        #[cfg(target_os = "windows")] Emulator::BizHawk => {
                            let [major, minor, patch, _] = match winver::get_file_version_info(PathBuf::from(emulator_path).join("EmuHawk.exe")) {
                                Ok(version) => version,
                                Err(e) => return cmd(future::err(e.into())),
                            };
                            let local_bizhawk_version = Version::new(major.into(), minor.into(), patch.into());
                            let required_bizhawk_version = include!(concat!(env!("OUT_DIR"), "/bizhawk_version.rs"));
                            match local_bizhawk_version.cmp(&required_bizhawk_version) {
                                Less => {
                                    self.page = Page::AskBizHawkUpdate { emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() };
                                    return Task::none()
                                }
                                Equal => {}
                                Greater => return cmd(future::err(Error::BizHawkVersionRegression)),
                            }
                            None
                        }
                        #[cfg(target_os = "linux")] Emulator::BizHawk => {
                            //TODO BizHawk version check on Linux
                            None
                        }
                        #[cfg(target_os = "linux")] Emulator::Pj64V3 | Emulator::Pj64V4 => unreachable!(),
                        #[cfg(target_os = "windows")] Emulator::Pj64V3 | Emulator::Pj64V4 => {
                            let [major, minor, _, _] = match winver::get_file_version_info(PathBuf::from(emulator_path).join("Project64.exe")) {
                                Ok(version) => version,
                                Err(winver::Error::Io { path, source }) if source.kind() == io::ErrorKind::NotFound => {
                                    let pj64_em_path = PathBuf::from(emulator_path).join("Project64-EM.exe");
                                    return cmd(async move {
                                        if fs::exists(pj64_em_path).await? {
                                            Ok(Message::Project64Error(Project64Error::Em))
                                        } else {
                                            Err(winver::Error::Io { path, source }.into())
                                        }
                                    })
                                }
                                Err(winver::Error::Io { source, .. }) if source.to_string() == "The specified resource type cannot be found in the image file. (os error 1813)" => {
                                    // Project64 version 1.6 does not include version info in the .exe file, so we assume that missing version info means 1.6
                                    [1, 6, 0, 0]
                                }
                                Err(e) => return cmd(future::err(e.into())),
                            };
                            Some(match (major, minor) {
                                (..=1, _) | (2, ..=3) => return cmd(future::ok(Message::Project64Error(Project64Error::Outdated([major, minor])))),
                                (2, 4..) | (3, _) => Emulator::Pj64V3,
                                (4, _) => Emulator::Pj64V4, //TODO warn about Project64 v4 being experimental?
                                (5.., _) => return cmd(future::err(Error::Project64TooNew)),
                            })
                        }
                    };
                    return cmd(future::ok(Message::LocateMultiworld(new_emulator)))
                },
                Page::AskBizHawkUpdate { ref emulator_path, ref multiworld_path } => {
                    let http_client = self.http_client.clone();
                    let emulator_path_buf = PathBuf::from(emulator_path.clone());
                    self.page = Page::InstallEmulator { update: true, emulator: Emulator::BizHawk, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() };
                    return cmd(async move {
                        //TODO also update prereqs
                        let version_str = include!(concat!(env!("OUT_DIR"), "/bizhawk_version.rs")).to_string();
                        let version_str = version_str.trim_end_matches(".0");
                        let release = Repo::new("TASEmulators", "BizHawk").release_by_tag(&http_client, version_str).await?.ok_or(Error::NoBizHawkReleases)?;
                        let (asset,) = release.assets.into_iter()
                            .filter(|asset| asset.name.ends_with(BIZHAWK_PLATFORM_SUFFIX))
                            .collect_tuple().ok_or(Error::MissingBizHawkAsset)?;
                        let response = http_client.get(asset.browser_download_url).send().await?.error_for_status()?.bytes().await?;
                        #[cfg(target_os = "linux")] {
                            let tar_file = async_compression::tokio::bufread::GzipDecoder::new(Cursor::new(Vec::from(response)));
                            tokio_tar::Archive::new(tar_file).unpack(&emulator_path_buf).await.at(emulator_path_buf)?;
                        }
                        #[cfg(target_os = "windows")] {
                            let zip_file = async_zip::base::read::mem::ZipFileReader::new(response.into()).await?;
                            let entries = zip_file.file().entries().iter().enumerate().map(|(idx, entry)| Ok((idx, entry.filename().as_str()?.ends_with('/'), emulator_path_buf.join(entry.filename().as_str()?)))).try_collect::<_, Vec<_>, Error>()?;
                            for (idx, is_dir, path) in entries {
                                if is_dir {
                                    fs::create_dir_all(path).await?;
                                } else {
                                    if let Some(parent) = path.parent() {
                                        fs::create_dir_all(parent).await?;
                                    }
                                    let mut buf = Vec::default();
                                    zip_file.reader_with_entry(idx).await?.read_to_end_checked(&mut buf).await?;
                                    fs::write(path, &buf).await?;
                                }
                            }
                        }
                        Ok(Message::LocateMultiworld(None))
                    })
                }
                Page::InstallEmulator { .. } => unreachable!(),
                Page::LocateMultiworld { .. } | Page::InstallMultiworld { .. } => return cmd(future::ok(Message::InstallMultiworld)),
                Page::AskLaunch { emulator, ref emulator_path, ref multiworld_path } => {
                    if self.open_emulator {
                        match emulator {
                            Emulator::Dummy => unreachable!(),
                            Emulator::Flashcart => {
                                let multiworld_path = multiworld_path.as_ref().expect("multiworld app path must be set for flashcarts");
                                if let Err(e) = std::process::Command::new(multiworld_path).spawn() {
                                    return cmd(future::ready(Err(e).at(multiworld_path).map_err(Error::from)))
                                }
                            }
                            Emulator::EverDrive => {
                                let multiworld_path = multiworld_path.as_ref().expect("multiworld app path must be set for EverDrive");
                                if let Err(e) = std::process::Command::new(multiworld_path).spawn() {
                                    return cmd(future::ready(Err(e).at(multiworld_path).map_err(Error::from)))
                                }
                            }
                            Emulator::BizHawk => {
                                let emulator_path = emulator_path.as_ref().expect("emulator path must be set for BizHawk");
                                #[cfg(target_os = "linux")] let bizhawk_exe_name = "EmuHawkMono.sh";
                                #[cfg(target_os = "windows")] let bizhawk_exe_name = "EmuHawk.exe";
                                let bizhawk_path = Path::new(emulator_path).join(bizhawk_exe_name);
                                if let Err(e) = std::process::Command::new(&bizhawk_path).arg("--open-ext-tool-dll=OotrMultiworld").current_dir(emulator_path).spawn() {
                                    return cmd(future::ready(Err(e).at(bizhawk_path).map_err(Error::from)))
                                }
                            }
                            #[cfg(target_os = "linux")] Emulator::Pj64V3 | Emulator::Pj64V4 => unreachable!(),
                            #[cfg(target_os = "windows")] Emulator::Pj64V3 => {
                                let emulator_path = emulator_path.as_ref().expect("emulator path must be set for Project64 version 3");
                                let pj64_path = Path::new(emulator_path).join("Project64.exe");
                                if let Err(e) = std::process::Command::new(&pj64_path).current_dir(emulator_path).spawn() {
                                    return cmd(future::ready(Err(e).at(pj64_path).map_err(Error::from)))
                                }
                                let multiworld_path = multiworld_path.as_ref().expect("multiworld app path must be set for Project64 version 3");
                                if let Err(e) = std::process::Command::new(multiworld_path).spawn() {
                                    return cmd(future::ready(Err(e).at(multiworld_path).map_err(Error::from)))
                                }
                            }
                            #[cfg(target_os = "windows")] Emulator::Pj64V4 => {
                                let emulator_path = emulator_path.as_ref().expect("emulator path must be set for Project64 version 4");
                                let pj64_path = Path::new(emulator_path).join("Project64.exe");
                                if let Err(e) = std::process::Command::new(&pj64_path).current_dir(emulator_path).spawn() {
                                    return cmd(future::ready(Err(e).at(pj64_path).map_err(Error::from)))
                                }
                            }
                        }
                    }
                    return iced::exit()
                }
            },
            Message::CopyDebugInfo => if let Page::Error(ref e, ref mut debug_info_copied) = self.page {
                *debug_info_copied = true;
                return clipboard::write(e.to_markdown())
            } else {
                self.page = Page::Error(Arc::new(Error::CopyDebugInfo), false);
            },
            Message::DevFenhlGitHub => if let Err(e) = open("https://github.com/fenhl/OoT-Randomizer") {
                self.page = Page::Error(Arc::new(Error::Io(wheel::io::Error { inner: e, context: wheel::io::ErrorContext::Unknown })), false);
            },
            Message::DevFenhlWeb => if let Err(e) = open("https://ootrandomizer.com/generatorDev?version=devFenhl_") {
                self.page = Page::Error(Arc::new(Error::Io(wheel::io::Error { inner: e, context: wheel::io::ErrorContext::Unknown })), false);
            },
            Message::DiscordChannel => if let Err(e) = open("https://discord.com/channels/274180765816848384/476723801032491008") {
                self.page = Page::Error(Arc::new(Error::Io(wheel::io::Error { inner: e, context: wheel::io::ErrorContext::Unknown })), false);
            },
            Message::DiscordInvite => if let Err(e) = open("https://discord.gg/BGRrKKn") {
                self.page = Page::Error(Arc::new(Error::Io(wheel::io::Error { inner: e, context: wheel::io::ErrorContext::Unknown })), false);
            },
            Message::EmulatorPath(new_path) => if let Page::LocateEmulator { ref mut emulator_path, .. } = self.page { *emulator_path = new_path },
            Message::Error(e) => self.page = Page::Error(e, false),
            Message::Exit => return iced::exit(),
            Message::InstallMultiworld => {
                let (emulator, emulator_path, multiworld_path) = match self.page {
                    Page::LocateEmulator { emulator, ref emulator_path, ref multiworld_path, .. } |
                    Page::InstallEmulator { emulator, ref emulator_path, ref multiworld_path, .. } => (emulator, Some(emulator_path.clone()), multiworld_path.clone()),
                    Page::InstallMultiworld { emulator, ref emulator_path, ref multiworld_path, .. } => (emulator, emulator_path.clone(), multiworld_path.clone()),
                    Page::LocateMultiworld { emulator, ref emulator_path, ref multiworld_path } => (emulator, emulator_path.clone(), Some(multiworld_path.clone())),
                    _ => unreachable!(),
                };
                self.page = Page::InstallMultiworld { emulator, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone(), config_write_failed: false };
                match emulator {
                    Emulator::Dummy => unreachable!(),
                    Emulator::Flashcart => {
                        let create_desktop_shortcut = self.create_multiworld_desktop_shortcut;
                        return cmd(async move {
                            let mut new_mw_config = Config::load().await?;
                            new_mw_config.default_frontend = Some(Emulator::Flashcart);
                            new_mw_config.save().await?;
                            let multiworld_path = PathBuf::from(multiworld_path.expect("multiworld app path must be set for Flashcart executable"));
                            fs::create_dir_all(multiworld_path.parent().ok_or(Error::Root)?).await?;
                            #[cfg(all(target_os = "linux", debug_assertions))] fs::write(&multiworld_path, include_bytes!("../../../target/debug/multiworld-gui")).await?;
                            #[cfg(all(target_os = "linux", not(debug_assertions)))] fs::write(&multiworld_path, include_bytes!("../../../target/release/multiworld-gui")).await?;
                            #[cfg(all(target_os = "linux"))] fs::set_permissions(&multiworld_path, std::fs::Permissions::from_mode(0o755)).await?;
                            #[cfg(all(target_os = "windows", debug_assertions))] fs::write(&multiworld_path, include_bytes!("../../../target/debug/multiworld-gui.exe")).await?;
                            #[cfg(all(target_os = "windows", not(debug_assertions)))] fs::write(&multiworld_path, include_bytes!("../../../target/release/multiworld-gui.exe")).await?;
                            #[cfg(target_os = "windows")] {
                                let base_dirs = BaseDirs::new().ok_or(Error::MissingHomeDir)?;
                                ShellLink::new(&multiworld_path)?
                                    .create_lnk(base_dirs.data_dir().join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Mido's House Multiworld.lnk"))?;
                                if create_desktop_shortcut {
                                    let user_dirs = UserDirs::new().ok_or(Error::MissingHomeDir)?;
                                    ShellLink::new(multiworld_path)?
                                        .create_lnk(user_dirs.desktop_dir().ok_or(Error::MissingDesktopDir)?.join("Mido's House Multiworld.lnk"))?;
                                }
                            }
                            Ok(Message::MultiworldInstalled)
                        })
                    },
                    Emulator::EverDrive => {
                        let create_desktop_shortcut = self.create_multiworld_desktop_shortcut;
                        return cmd(async move {
                            let mut new_mw_config = Config::load().await?;
                            new_mw_config.default_frontend = Some(Emulator::EverDrive);
                            new_mw_config.save().await?;
                            let multiworld_path = PathBuf::from(multiworld_path.expect("multiworld app path must be set for Project64"));
                            fs::create_dir_all(multiworld_path.parent().ok_or(Error::Root)?).await?;
                            #[cfg(all(target_os = "linux", debug_assertions))] fs::write(&multiworld_path, include_bytes!("../../../target/debug/multiworld-gui")).await?;
                            #[cfg(all(target_os = "linux", not(debug_assertions)))] fs::write(&multiworld_path, include_bytes!("../../../target/release/multiworld-gui")).await?;
                            #[cfg(all(target_os = "windows", debug_assertions))] fs::write(&multiworld_path, include_bytes!("../../../target/debug/multiworld-gui.exe")).await?;
                            #[cfg(all(target_os = "windows", not(debug_assertions)))] fs::write(&multiworld_path, include_bytes!("../../../target/release/multiworld-gui.exe")).await?;
                            #[cfg(target_os = "windows")] {
                                let base_dirs = BaseDirs::new().ok_or(Error::MissingHomeDir)?;
                                ShellLink::new(&multiworld_path)?
                                    .create_lnk(base_dirs.data_dir().join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Mido's House Multiworld.lnk"))?;
                                if create_desktop_shortcut {
                                    let user_dirs = UserDirs::new().ok_or(Error::MissingHomeDir)?;
                                    ShellLink::new(multiworld_path)?
                                        .create_lnk(user_dirs.desktop_dir().ok_or(Error::MissingDesktopDir)?.join("Mido's House Multiworld.lnk"))?;
                                }
                            }
                            Ok(Message::MultiworldInstalled)
                        })
                    }
                    Emulator::BizHawk => return cmd(async move {
                        let mut new_mw_config = Config::load().await?;
                        new_mw_config.default_frontend = Some(Emulator::BizHawk);
                        new_mw_config.save().await?;
                        let emulator_dir = PathBuf::from(emulator_path.expect("emulator path must be set for BizHawk"));
                        let external_tools_dir = emulator_dir.join("ExternalTools");
                        fs::create_dir(&external_tools_dir).await.exist_ok()?;
                        #[cfg(target_os = "linux")] {
                            let dlls_dir = emulator_dir.join("dll");
                            fs::create_dir(&dlls_dir).await.exist_ok()?;
                            #[cfg(debug_assertions)] fs::write(dlls_dir.join("libmultiworld.so"), include_bytes!("../../../target/debug/libmultiworld.so")).await?;
                            #[cfg(not(debug_assertions))] fs::write(dlls_dir.join("libmultiworld.so"), include_bytes!("../../../target/release/libmultiworld.so")).await?;
                        }
                        #[cfg(target_os = "windows")] {
                            #[cfg(debug_assertions)] fs::write(external_tools_dir.join("multiworld.dll"), include_bytes!("../../../target/debug/multiworld.dll")).await?; //TODO test if placing in `dll` works, use that if it does to keep the external tools menu clean
                            #[cfg(not(debug_assertions))] fs::write(external_tools_dir.join("multiworld.dll"), include_bytes!("../../../target/release/multiworld.dll")).await?; //TODO test if placing in `dll` works, use that if it does to keep the external tools menu clean
                        }
                        #[cfg(debug_assertions)] fs::write(external_tools_dir.join("OotrMultiworld.dll"), include_bytes!("../../multiworld-bizhawk/OotrMultiworld/src/bin/Debug/net48/OotrMultiworld.dll")).await?;
                        #[cfg(not(debug_assertions))] fs::write(external_tools_dir.join("OotrMultiworld.dll"), include_bytes!("../../multiworld-bizhawk/OotrMultiworld/src/bin/Release/net48/OotrMultiworld.dll")).await?;
                        Ok(Message::MultiworldInstalled)
                    }),
                    Emulator::Pj64V3 | Emulator::Pj64V4 => {
                        let create_desktop_shortcut = self.create_multiworld_desktop_shortcut;
                        return cmd(async move {
                            let emulator_dir = PathBuf::from(emulator_path.expect("emulator path must be set for Project64"));
                            let multiworld_path = match emulator {
                                Emulator::Pj64V3 => {
                                    let multiworld_path = PathBuf::from(multiworld_path.expect("multiworld app path must be set for Project64"));
                                    fs::create_dir_all(multiworld_path.parent().ok_or(Error::Root)?).await?;
                                    multiworld_path
                                }
                                Emulator::Pj64V4 => {
                                    let project_dirs = ProjectDirs::from("net", "Fenhl", "OoTR Multiworld").ok_or(Error::MissingHomeDir)?;
                                    let cache_dir = project_dirs.cache_dir();
                                    fs::create_dir_all(cache_dir).await?;
                                    cache_dir.join("gui.exe")
                                }
                                _ => unreachable!(),
                            };
                            #[cfg(all(target_os = "windows", debug_assertions))] fs::write(&multiworld_path, include_bytes!("../../../target/debug/multiworld-gui.exe")).await?;
                            #[cfg(all(target_os = "windows", not(debug_assertions)))] fs::write(&multiworld_path, include_bytes!("../../../target/release/multiworld-gui.exe")).await?;
                            #[cfg(target_os = "windows")] if let Emulator::Pj64V3 = emulator {
                                let base_dirs = BaseDirs::new().ok_or(Error::MissingHomeDir)?;
                                ShellLink::new(&multiworld_path)?
                                    .create_lnk(base_dirs.data_dir().join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Mido's House Multiworld.lnk"))?;
                                if create_desktop_shortcut {
                                    let user_dirs = UserDirs::new().ok_or(Error::MissingHomeDir)?;
                                    ShellLink::new(multiworld_path)?
                                        .create_lnk(user_dirs.desktop_dir().ok_or(Error::MissingDesktopDir)?.join("Mido's House Multiworld.lnk"))?;
                                }
                            }
                            let scripts_path = emulator_dir.join("Scripts");
                            fs::create_dir(&scripts_path).await.exist_ok()?;
                            let script_path = scripts_path.join("ootrmw.js");
                            fs::write(&script_path, include_bytes!("../../../assets/ootrmw-pj64.js")).await?;
                            let mut new_mw_config = Config::load().await?;
                            new_mw_config.default_frontend = Some(Emulator::Pj64V3);
                            new_mw_config.pj64_script_path = Some(script_path);
                            new_mw_config.save().await?;
                            let config_path = emulator_dir.join("Config");
                            fs::create_dir(&config_path).await.exist_ok()?;
                            let config_path = config_path.join("Project64.cfg");
                            let mut config = match tokio::fs::read_to_string(&config_path).await {
                                Ok(config) => serde_ini::from_str(&config)?,
                                Err(e) if e.kind() == io::ErrorKind::NotFound => Pj64Config::default(),
                                Err(e) => return Err(e).at(&config_path).map_err(Error::from),
                            };
                            config.settings.basic_mode = 0;
                            config.debugger.debugger = 1;
                            match fs::write(config_path, serde_ini::to_vec(&config)?).await {
                                Ok(_) => Ok(Message::MultiworldInstalled),
                                Err(wheel::io::Error { inner, .. }) if inner.raw_os_error() == Some(32) => Ok(Message::ConfigWriteFailed),
                                Err(e) => Err(e.into()),
                            }
                        })
                    }
                }
            }
            Message::LocateMultiworld(new_emulator) => {
                let (emulator, emulator_path, multiworld_path) = match self.page {
                    Page::SelectEmulator { ref mut emulator, ref emulator_path, ref multiworld_path, .. } => (emulator.as_mut().expect("Continue clicked with no emulator selected"), emulator_path.clone(), multiworld_path.clone()),
                    Page::LocateEmulator { ref mut emulator, ref emulator_path, ref multiworld_path, .. } | Page::InstallEmulator { ref mut emulator, ref emulator_path, ref multiworld_path, .. } => (emulator, Some(emulator_path.clone()), multiworld_path.clone()),
                    Page::EmulatorWarning { ref mut emulator, ref emulator_path, ref multiworld_path, .. } => (emulator, emulator_path.clone(), multiworld_path.clone()),
                    _ => unreachable!(),
                };
                if let Some(new_emulator) = new_emulator {
                    // To keep the UI simple, we only show one “Project64” option.
                    // If we're asked to install Project64, we'll install the latest release (currently hardcoded to v3, will be adjusted once v4 releases)
                    // If multiworld is installed for an existing copy of Project64, we check its metadata for the major version number, then adjust the choice here.
                    *emulator = new_emulator;
                }
                let emulator = *emulator;
                match emulator {
                    Emulator::Dummy => unreachable!(),
                    Emulator::BizHawk | Emulator::Pj64V4 => return cmd(future::ok(Message::InstallMultiworld)),
                    Emulator::EverDrive | Emulator::Flashcart | Emulator::Pj64V3 => {
                        let multiworld_path = if let Some(multiworld_path) = multiworld_path {
                            multiworld_path
                        } else {
                            #[cfg(target_os = "windows")] if let Some(base_dirs) = BaseDirs::new() {
                                let multiworld_path = base_dirs.data_local_dir().join("Programs").join("Mido's House Multiworld.exe");
                                let Ok(multiworld_path) = multiworld_path.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                multiworld_path
                            } else {
                                String::default()
                            }
                            #[cfg(target_os = "linux")] if let Some(user_dirs) = UserDirs::new() {
                                let multiworld_path = user_dirs.home_dir().join("bin").join("mhmw");
                                let Ok(multiworld_path) = multiworld_path.into_os_string().into_string() else { return cmd(future::err(Error::NonUtf8Path)) };
                                multiworld_path
                            } else {
                                String::default()
                            }
                        };
                        self.page = Page::LocateMultiworld { multiworld_path, emulator, emulator_path };
                    }
                }
            }
            Message::MultiworldInstalled => if let Page::InstallMultiworld { emulator, ref emulator_path, ref multiworld_path, .. } = self.page {
                self.page = Page::AskLaunch { emulator, emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone() };
            },
            Message::MultiworldPath(new_path) => if let Page::LocateMultiworld { ref mut multiworld_path, .. } = self.page { *multiworld_path = new_path },
            Message::NewIssue => if let Page::Error(ref e, _) = self.page {
                let mut issue_url = match Url::parse("https://github.com/midoshouse/ootr-multiworld/issues/new") {
                    Ok(issue_url) => issue_url,
                    Err(e) => return cmd(future::err(e.into())),
                };
                issue_url.query_pairs_mut().append_pair("body", &e.to_markdown());
                if let Err(e) = open(issue_url.to_string()) {
                    self.page = Page::Error(Arc::new(Error::Io(wheel::io::Error { inner: e, context: wheel::io::ErrorContext::Unknown })), false);
                }
            } else {
                self.page = Page::Error(Arc::new(Error::CopyDebugInfo), false);
            },
            Message::Nop => {}
            Message::OotmmMultiworldGuide => if let Err(e) = open("https://ootmm.com/multiplayer") {
                self.page = Page::Error(Arc::new(Error::Io(wheel::io::Error { inner: e, context: wheel::io::ErrorContext::Unknown })), false);
            },
            Message::PlatformSupport => if let Err(e) = open("https://midos.house/mw/platforms") {
                self.page = Page::Error(Arc::new(Error::Io(wheel::io::Error { inner: e, context: wheel::io::ErrorContext::Unknown })), false);
            },
            Message::Project64Error(kind) => if let Page::LocateEmulator { ref emulator_path, ref multiworld_path, .. } = self.page {
                self.page = Page::Project64Error { emulator_path: emulator_path.clone(), multiworld_path: multiworld_path.clone(), kind };
            },
            Message::SetCreateEmulatorDesktopShortcut(create_desktop_shortcut) => self.create_emulator_desktop_shortcut = create_desktop_shortcut,
            Message::SetCreateMultiworldDesktopShortcut(create_desktop_shortcut) => self.create_multiworld_desktop_shortcut = create_desktop_shortcut,
            Message::SetEmulator(new_emulator) => if let Page::SelectEmulator { ref mut emulator, .. } = self.page { *emulator = Some(new_emulator) },
            Message::SetInstallEmulator(new_install_emulator) => if let Page::LocateEmulator { ref mut install_emulator, .. } = self.page { *install_emulator = new_install_emulator },
            Message::SetOpenEmulator(open_emulator) => self.open_emulator = open_emulator,
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let (top, prev_btn, next_btn) = match self.page {
            Page::Error(ref e, debug_info_copied) => (
                Into::<Element<'_, Message>>::into(Column::new()
                    .push(Text::new("Error").size(24))
                    .push(Text::new("An error occured while trying to install Mido's House Multiworld:"))
                    .push(Text::new(e.to_string()))
                    .push(Row::new()
                        .push(Button::new(Text::new("Copy debug info")).on_press(Message::CopyDebugInfo))
                        .push(Text::new(if debug_info_copied { "Copied!" } else { "for pasting into Discord" }))
                        .align_y(iced::Alignment::Center)
                        .spacing(8)
                    )
                    .push(Text::new("Support").size(24))
                    .push("This is a bug in Mido's House Multiworld. Please report it:")
                    .push(Row::new()
                        .push(Text::new("• "))
                        .push(Button::new(Text::new("Open a GitHub issue")).on_press(Message::NewIssue))
                        .align_y(iced::Alignment::Center)
                        .spacing(8)
                    )
                    .push(Text::new("• Or post in #setup-support on the OoT Randomizer Discord. Please ping @fenhl in your message."))
                    .push(Row::new()
                        .push(Button::new(Text::new("invite link")).on_press(Message::DiscordInvite))
                        .push(Button::new(Text::new("direct channel link")).on_press(Message::DiscordChannel))
                        .spacing(8)
                    )
                    .push(Text::new("• Or post in #general on the OoTR MW Tournament Discord."))
                    .spacing(8)),
                false,
                None,
            ),
            Page::Elevated => (
                Text::new("The installer has been reopened with admin permissions. Please continue there.").into(),
                false,
                None,
            ),
            Page::SelectEmulator { emulator, .. } => (
                {
                    let mut col = Column::new();
                    col = col.push(Text::new("Which console or emulator do you want to use?"));
                    col = col.push(Text::new("Multiworld can be added to an existing installation of the selected emulator, or it can install the emulator for you."));
                    for iter_emulator in all().filter(Emulator::is_supported) {
                        col = col.push(Radio::new(iter_emulator.to_string(), iter_emulator, emulator, Message::SetEmulator));
                    }
                    col = col.push(Text::new("Looking for a different console or emulator?"));
                    col = col.push(Button::new(Text::new("See platform support status")).on_press(Message::PlatformSupport));
                    col.spacing(8).into()
                },
                false,
                Some({
                    let mut row = Row::new();
                    #[cfg(target_os = "windows")] if matches!(emulator, Some(Emulator::Pj64V3 | Emulator::Pj64V4)) && !is_elevated() {
                        row = row.push(Image::new(image::Handle::from_bytes(include_bytes!("../../../assets/uac.png").to_vec())).height(Length::Fixed(20.0)));
                    }
                    row = row.push(Text::new("Continue"));
                    (Into::<Element<'_, Message>>::into(row.align_y(iced::Alignment::Center).spacing(8)), emulator.is_some())
                })
            ),
            Page::EmulatorWarning { emulator, .. } => (
                match emulator {
                    Emulator::EverDrive => Column::new()
                        .push(Text::new("Warnings").size(24))
                        .push("• EverDrive support is currently experimental and requires Fenhl's branch of the randomizer.")
                        .push(Row::new()
                            .push(Button::new("Generate Seed").on_press(Message::DevFenhlWeb))
                            .push(Button::new("GitHub Source").on_press(Message::DevFenhlGitHub))
                            .spacing(8)
                        )
                        .push("• You will need an EverDrive with a USB port (EverDrive 3.0 or EverDrive X7) and a USB cable that supports data.")
                        .spacing(8)
                        .into(),
                    Emulator::Flashcart => Column::new()
                        .push(Text::new("Warnings").size(24))
                        .push("• Console support is currently experimental and requires Fenhl's branch of the randomizer.")
                        .push(Row::new()
                            .push(Button::new("Generate Seed").on_press(Message::DevFenhlWeb))
                            .push(Button::new("GitHub Source").on_press(Message::DevFenhlGitHub))
                            .spacing(8)
                        )
                        .push("• For N64, you will need a Summercart64, 64Drive, or an EverDrive with a USB port (EverDrive 3.0 or EverDrive X7), as well as a USB cable that supports data.")
                        .push("• For Wii, you will need two FTDI chipset USB-to-serial adapters (FT232R, FT232H, or FT230X) connected via a null modem adapter.")
                        .spacing(8)
                        .into(),
                    _ => unreachable!(),
                },
                true,
                Some((Text::new("Understood").into(), true))
            ),
            Page::LocateEmulator { emulator, install_emulator, ref emulator_path, .. } => (
                {
                    let mut col = Column::new();
                    col = col.push(Radio::new(format!("Install {emulator} to:"), true, Some(install_emulator), Message::SetInstallEmulator));
                    col = col.push(Radio::new(format!("I already have {emulator} at:"), false, Some(install_emulator), Message::SetInstallEmulator));
                    col = col.push(Row::new()
                        .push(TextInput::new(&if install_emulator {
                            Cow::Owned(format!("{emulator} target folder"))
                        } else {
                            match emulator {
                                Emulator::Dummy | Emulator::EverDrive | Emulator::Flashcart => unreachable!(),
                                Emulator::BizHawk => {
                                    #[cfg(target_os = "linux")] { Cow::Borrowed("The folder with EmuHawkMono.sh in it") }
                                    #[cfg(target_os = "windows")] { Cow::Borrowed("The folder with EmuHawk.exe in it") }
                                }
                                Emulator::Pj64V3 | Emulator::Pj64V4 => Cow::Borrowed("The folder with Project64.exe in it"),
                            }
                        }, emulator_path).on_input(Message::EmulatorPath).on_paste(Message::EmulatorPath).padding(5))
                        .push(Button::new(Text::new("Browse…")).on_press(Message::BrowseEmulatorPath))
                        .align_y(iced::Alignment::Center)
                        .spacing(8)
                    );
                    #[cfg(target_os = "windows")] if install_emulator && matches!(emulator, Emulator::Pj64V3 | Emulator::Pj64V4) {
                        col = col.push(Checkbox::new(self.create_emulator_desktop_shortcut).label("Create desktop shortcut").on_toggle(Message::SetCreateEmulatorDesktopShortcut));
                    }
                    col.spacing(8).into()
                },
                true,
                Some({
                    let mut row = Row::new();
                    #[cfg(target_os = "windows")] if emulator == Emulator::BizHawk && install_emulator && !is_elevated() {
                        row = row.push(Image::new(image::Handle::from_bytes(include_bytes!("../../../assets/uac.png").to_vec())).height(Length::Fixed(20.0)));
                    }
                    row = row.push(if install_emulator { Text::new(format!("Install {emulator}")) } else { Text::new("Continue") });
                    (Into::<Element<'_, Message>>::into(row.align_y(iced::Alignment::Center).spacing(8)), !emulator_path.is_empty())
                }),
            ),
            Page::AskBizHawkUpdate { .. } => (
                Column::new()
                    .push("The selected copy of BizHawk is too old to run Mido's House Multiworld. Do you want to update it to the latest version?")
                    .push("Warning: Updating BizHawk can sometimes reset BizHawk's settings. If you see an error message saying “It appears your config file (config.ini) is corrupted”, DO NOT close or click OK; make a backup of the file “config.ini” in your BizHawk folder first.")
                    .spacing(8)
                    .into(),
                true,
                Some((Text::new("Update BizHawk").into(), true))
            ),
            Page::Project64Error { kind: Project64Error::Outdated([major, minor]), .. } => (
                Column::new()
                    .push(Text::new("Error").size(24))
                    .push(Text::new(format!("The selected copy of Project64 is too old to run Mido's House Multiworld. It appears to be version {major}.{minor}, but version 2.4 or newer is required.")))
                    .push(Text::new("Suggested actions").size(24))
                    .push("• Click “Back” and select “Install Project64” to get the latest version.") //TODO directly offer to update Project64?
                    .push("• Or click “Back” twice and select a different emulator or console.")
                    .spacing(8)
                    .into(),
                true,
                None,
            ),
            Page::Project64Error { kind: Project64Error::Em, .. } => (
                Column::new()
                    .push(Text::new("Error").size(24))
                    .push("The selected folder appears to be a copy of Project64-EM, which is a modified version of Project64 and is not supported by Mido's House Multiworld.")
                    .push(Text::new("Suggested actions").size(24))
                    .push("• If you want to play OoTR, click “Back” and select or install a different emulator, such as regular Project64.")
                    .push("• If you want to play OoTMM, please instead follow")
                    .push(Row::new()
                        .push(Button::new("the OoTMM multiworld guide").on_press(Message::OotmmMultiworldGuide))
                        .push(".")
                        .align_y(iced::Alignment::Center)
                        .spacing(8)
                    )
                    .spacing(8)
                    .into(),
                true,
                None,
            ),
            Page::InstallEmulator { update: true, emulator, .. } => (Text::new(format!("Updating {emulator}, please wait…")).into(), false, None),
            Page::InstallEmulator { update: false, emulator, .. } => (Text::new(format!("Installing {emulator}, please wait…")).into(), false, None),
            Page::LocateMultiworld { ref multiworld_path, .. } => (
                {
                    let mut col = Column::new()
                        .push(Text::new("Install Multiworld to:"))
                        .push(Row::new()
                            .push(TextInput::new("Multiworld target folder", multiworld_path).on_input(Message::MultiworldPath).on_paste(Message::MultiworldPath).padding(5))
                            .push(Button::new(Text::new("Browse…")).on_press(Message::BrowseMultiworldPath))
                            .align_y(iced::Alignment::Center)
                            .spacing(8)
                        );
                    #[cfg(target_os = "windows")] {
                        col = col.push(Checkbox::new(self.create_multiworld_desktop_shortcut).label("Create desktop shortcut").on_toggle(Message::SetCreateMultiworldDesktopShortcut));
                    }
                    col.spacing(8).into()
                },
                true,
                Some((Text::new("Install Multiworld").into(), !multiworld_path.is_empty())),
            ),
            Page::InstallMultiworld { config_write_failed: true, emulator, .. } => (
                Text::new(format!("Could not adjust {emulator} settings. Please close {emulator} and try again.")).into(),
                true,
                Some((Text::new("Try Again").into(), true)),
            ),
            Page::InstallMultiworld { config_write_failed: false, .. } => (Text::new("Installing multiworld, please wait…").into(), false, None),
            Page::AskLaunch { emulator, .. } => (
                {
                    let mut col = Column::new();
                    col = col.push(Text::new("Multiworld has been installed."));
                    match emulator {
                        Emulator::Dummy => unreachable!(),
                        Emulator::Flashcart => {
                            col = col.push(Checkbox::new(self.open_emulator).label("Open Multiworld now").on_toggle(Message::SetOpenEmulator));
                        }
                        Emulator::EverDrive => {
                            col = col.push(Checkbox::new(self.open_emulator).label("Open Multiworld now").on_toggle(Message::SetOpenEmulator));
                        }
                        Emulator::BizHawk => {
                            col = col.push(Text::new("To play multiworld, in BizHawk, select Tools → External Tool → Mido's House Multiworld."));
                            col = col.push(Checkbox::new(self.open_emulator).label("Open BizHawk now").on_toggle(Message::SetOpenEmulator));
                        }
                        Emulator::Pj64V3 => {
                            col = col.push(Text::new("To play multiworld, open the “Mido's House Multiworld” app and follow its instructions."));
                            col = col.push(Checkbox::new(self.open_emulator).label("Open Multiworld and Project64 now").on_toggle(Message::SetOpenEmulator));
                        }
                        Emulator::Pj64V4 => {
                            col = col.push(Text::new("To play multiworld, in Project64, select Debugger → Scripts → ootrmw.js and click Run."));
                            col = col.push(Checkbox::new(self.open_emulator).label("Open Project64 now").on_toggle(Message::SetOpenEmulator));
                        }
                    }
                    col.spacing(8).into()
                },
                true,
                Some((Text::new("Finish").into(), true)),
            ),
        };
        Column::new()
            .push(Scrollable::new(
                Row::new()
                    .push(top)
                    .push(Space::default().width(Length::Shrink)) // to avoid overlap with the scrollbar
                    .spacing(16)
            ).height(Length::Fill))
            .push({
                let mut bottom_row = Row::new()
                    .push(if prev_btn {
                        Element::from(Button::new(Text::new("Back")).on_press(Message::Back))
                    } else {
                        Text::new(format!("version {}{}", env!("CARGO_PKG_VERSION"), {
                            #[cfg(debug_assertions)] { " (debug)" }
                            #[cfg(not(debug_assertions))] { "" }
                        })).into()
                    })
                    .push(Space::default().width(Length::Fill));
                if let Some((btn_content, enabled)) = next_btn {
                    let mut next_btn = Button::new(btn_content);
                    if enabled { next_btn = next_btn.on_press(Message::Continue) }
                    bottom_row = bottom_row.push(next_btn);
                }
                bottom_row.align_y(iced::Alignment::Center).spacing(8)
            })
            .spacing(8)
            .padding(8)
            .into()
    }
}

#[derive(clap::Parser)]
#[clap(version)]
struct Args {
    #[clap(long, value_enum)]
    emulator: Option<Emulator>,
}

#[wheel::main]
fn main(Args { mut emulator }: Args) -> iced::Result {
    fn theme(_: &State) -> Option<Theme> { wheel::gui::theme() }

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    // RefCell as workaround for https://github.com/iced-rs/iced/issues/3080
    let (icon, icon_error) = match icon::from_file_data(include_bytes!("../../../assets/icon.ico"), Some(ImageFormat::Ico)) {
        Ok(icon) => (Some(icon), RefCell::new(None)),
        Err(e) => (None, RefCell::new(Some(e))),
    };
    if let Ok(only_emulator) = all().filter(Emulator::is_supported).exactly_one() {
        emulator.get_or_insert(only_emulator);
    }
    iced::application(move || {
        let task = if emulator.is_some() { cmd(future::ok(Message::Continue)) } else { Task::none() };
        (State::new(icon_error.borrow_mut().take(), emulator), task)
    }, State::update, State::view)
        .title(State::title)
        .window(window::Settings {
            size: Size { width: 400.0, height: 360.0 },
            icon,
            ..window::Settings::default()
        })
        .theme(theme)
        .run()
}
