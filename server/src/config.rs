use std::{env, ffi::OsString, net::SocketAddr, path::PathBuf, sync::Arc};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};

const USERNAME: &str = "NPM_SHIELD_USERNAME";
const PASSWORD: &str = "NPM_SHIELD_PASSWORD";
const LISTEN: &str = "NPM_SHIELD_LISTEN";
const DATA_DIR: &str = "NPM_SHIELD_DATA_DIR";

/// Source of the current time; tests substitute their own.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

// No `Debug`: it would make it easy to log the password.
#[derive(Clone)]
pub struct Config {
    pub username: String,
    pub password: String,
    pub listen: SocketAddr,
    pub data_dir: PathBuf,
    /// npm registry address, without a trailing slash.
    pub upstream_url: String,
    /// Weekly downloads API address, without a trailing slash.
    pub downloads_url: String,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::from_vars(|name| env::var_os(name))
    }

    /// An empty variable counts as unset.
    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        let var = |name: &str| var(name).filter(|value| !value.is_empty());
        let text = |name: &str| {
            var(name)
                .map(|value| {
                    value.into_string().map_err(|_| {
                        anyhow!("переменная окружения {name} содержит недопустимые символы")
                    })
                })
                .transpose()
        };

        let (username, password) = match (text(USERNAME)?, text(PASSWORD)?) {
            (Some(username), Some(password)) => (username, password),
            (None, Some(_)) => bail!("не задана переменная окружения {USERNAME}"),
            (Some(_), None) => bail!("не задана переменная окружения {PASSWORD}"),
            (None, None) => bail!("не заданы переменные окружения {USERNAME} и {PASSWORD}"),
        };
        let listen = text(LISTEN)?.unwrap_or_else(|| "127.0.0.1:4873".into());
        let listen = listen
            .parse()
            .with_context(|| format!("{LISTEN}: ожидается IP:порт, получено «{listen}»"))?;

        Ok(Self {
            username,
            password,
            listen,
            data_dir: var(DATA_DIR).map_or_else(|| "./data".into(), PathBuf::from),
            upstream_url: "https://registry.npmjs.org".into(),
            downloads_url: "https://api.npmjs.org/downloads/point/last-week".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(vars: &[(&str, &str)]) -> Result<Config> {
        Config::from_vars(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    }

    fn error(vars: &[(&str, &str)]) -> String {
        format!("{:#}", load(vars).err().expect("config must be rejected"))
    }

    #[test]
    fn names_the_missing_credential() {
        let no_username = error(&[(PASSWORD, "p")]);
        assert!(no_username.contains(USERNAME) && !no_username.contains(PASSWORD));

        let empty_password = error(&[(USERNAME, "u"), (PASSWORD, "")]);
        assert!(empty_password.contains(PASSWORD) && !empty_password.contains(USERNAME));

        let neither = error(&[]);
        assert!(neither.contains(USERNAME) && neither.contains(PASSWORD));
    }

    #[test]
    fn applies_defaults_and_overrides() {
        let config = load(&[(USERNAME, "u"), (PASSWORD, "p")]).unwrap();
        assert_eq!(config.listen, "127.0.0.1:4873".parse().unwrap());
        assert_eq!(config.data_dir, PathBuf::from("./data"));

        let config = load(&[
            (USERNAME, "u"),
            (PASSWORD, "p"),
            (LISTEN, "0.0.0.0:80"),
            (DATA_DIR, "/data"),
        ])
        .unwrap();
        assert_eq!(config.listen, "0.0.0.0:80".parse().unwrap());
        assert_eq!(config.data_dir, PathBuf::from("/data"));
    }

    #[test]
    fn rejects_a_bad_listen_address() {
        let message = error(&[(USERNAME, "u"), (PASSWORD, "p"), (LISTEN, "4873")]);
        assert!(message.contains(LISTEN));
    }
}
