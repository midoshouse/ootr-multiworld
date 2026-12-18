use {
    std::{
        collections::BTreeMap,
        fs,
        path::PathBuf,
    },
    chrono::prelude::*,
    if_chain::if_chain,
    serde::{
        Deserialize,
        Serialize,
    },
    url::Url,
    wheel::io::Annotate as _,
    crate::frontend::Kind as Frontend,
};
#[cfg(unix)] use xdg::BaseDirectories;
#[cfg(windows)] use directories::ProjectDirs;

fn default_websocket_hostname() -> String { format!("mw.midos.house") }

#[derive(Clone, Deserialize, Serialize)]
pub struct Config {
    pub default_frontend: Option<Frontend>,
    pub dismiss_maintenance_notices_until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub log: bool,
    #[serde(default)]
    pub login_tokens: BTreeMap<crate::IdentityProvider, String>,
    #[serde(default)]
    pub refresh_tokens: BTreeMap<crate::IdentityProvider, String>,
    pub pj64_script_path: Option<PathBuf>,
    #[serde(default = "default_websocket_hostname")]
    pub websocket_hostname: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)] FsJson(#[from] wheel::fs::JsonError),
    #[error(transparent)] Io(#[from] wheel::io::Error),
    #[error(transparent)] Json(#[from] serde_json::Error),
    #[cfg(windows)]
    #[error("failed to find project folder")]
    ProjectDirs,
}

impl Config {
    pub fn blocking_load() -> Result<Self, Error> { //TODO update callers of this function to handle broken config files interactively (delete/edit/retry)
        let path = {
            #[cfg(unix)] {
                BaseDirectories::new().find_config_file("midos-house/multiworld.json")
            }
            #[cfg(windows)] {
                Some(ProjectDirs::from("net", "Fenhl", "OoTR Multiworld").ok_or(Error::ProjectDirs)?.config_dir().join("config.json"))
            }
        };
        Ok(if_chain! {
            if let Some(path) = path;
            if path.exists();
            then {
                serde_json::from_str(&fs::read_to_string(&path).at(path)?)?
            } else {
                Self::default()
            }
        })
    }

    pub async fn load() -> Result<Self, Error> { //TODO update callers of this function to handle broken config files interactively (delete/edit/retry)
        let path = {
            #[cfg(unix)] {
                BaseDirectories::new().find_config_file("midos-house/multiworld.json")
            }
            #[cfg(windows)] {
                Some(ProjectDirs::from("net", "Fenhl", "OoTR Multiworld").ok_or(Error::ProjectDirs)?.config_dir().join("config.json"))
            }
        };
        Ok(if_chain! {
            if let Some(path) = path;
            if wheel::fs::exists(&path).await?;
            then {
                wheel::fs::read_json(path).await?
            } else {
                Self::default()
            }
        })
    }

    pub async fn save(&self) -> Result<(), Error> {
        let path = {
            #[cfg(unix)] {
                BaseDirectories::new().place_config_file("midos-house/multiworld.json").at_unknown()?
            }
            #[cfg(windows)] {
                let project_dirs = ProjectDirs::from("net", "Fenhl", "OoTR Multiworld").ok_or(Error::ProjectDirs)?;
                wheel::fs::create_dir_all(project_dirs.config_dir()).await?;
                project_dirs.config_dir().join("config.json")
            }
        };
        wheel::fs::write_json(path, self).await?;
        Ok(())
    }

    pub fn websocket_url(&self) -> Result<Url, url::ParseError> {
        Url::parse(&format!("wss://{}/v{}", self.websocket_hostname, crate::version().major))
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_frontend: None,
            dismiss_maintenance_notices_until: None,
            log: false,
            login_tokens: BTreeMap::default(),
            refresh_tokens: BTreeMap::default(),
            pj64_script_path: None,
            websocket_hostname: default_websocket_hostname(),
        }
    }
}
