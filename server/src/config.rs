//! What the environment says, see `README.md`.

use std::net::SocketAddr;
use std::path::PathBuf;

use crate::sign::Keys;
use crate::storage::S3;

pub const DATABASE: &str = "map.db";

pub struct Config {
    pub listen: SocketAddr,
    pub data: PathBuf,
    /// How people reach the server, without a slash at the end. What a request says about that is never believed.
    pub public_url: String,
    pub owner_token: String,
    /// Without it files are kept in the data folder.
    pub r2: Option<S3>,
}

impl Config {
    pub fn read(all: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |name: &str| filled(&all, name);
        let listen = listen(get)?;
        let owner_token = get("OWNER_TOKEN")
            .ok_or("OWNER_TOKEN must be set: whoever has it is the first admin")?;
        if owner_token.len() < 32 {
            return Err("OWNER_TOKEN must have at least 32 characters".into());
        }
        let public_url = match get("PUBLIC_URL") {
            None if listen.ip().is_unspecified() => {
                return Err(format!(
                    "PUBLIC_URL must say how people reach this server, as it listens on {listen}"
                ));
            }
            None => format!("http://{listen}"),
            Some(url) => address("PUBLIC_URL", &url)?,
        };
        Ok(Self {
            listen,
            data: data(get)?,
            public_url,
            owner_token,
            r2: r2(&all)?,
        })
    }
}

/// An empty setting is none.
fn filled(get: impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    let text = get(name)?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

pub fn listen(get: impl Fn(&str) -> Option<String>) -> Result<SocketAddr, String> {
    filled(get, "LISTEN")
        .unwrap_or_else(|| "127.0.0.1:47900".into())
        .parse()
        .map_err(|_| "LISTEN must look like 127.0.0.1:47900".into())
}

fn data(get: impl Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    let folder = filled(get, "DATA_DIR").ok_or("DATA_DIR must name the folder for the database")?;
    Ok(folder.into())
}

pub fn database(get: impl Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    Ok(data(get)?.join(DATABASE))
}

fn address(name: &str, url: &str) -> Result<String, String> {
    let url = url.trim_end_matches('/');
    let whole = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    match whole {
        Some(rest) if !rest.is_empty() && !rest.contains(['?', '#', ' ', '"']) => Ok(url.into()),
        _ => Err(format!("{name} must be an address with https://")),
    }
}

fn plain(name: &str, text: &str) -> Result<(), String> {
    let fits = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    if !text.is_empty() && text.bytes().all(fits) && text.bytes().any(|b| b != b'.') {
        Ok(())
    } else {
        Err(format!("{name} has a character that does not belong there"))
    }
}

/// Only without any of its settings are the files kept in a folder. One that is there but empty was forgotten.
fn r2(get: impl Fn(&str) -> Option<String>) -> Result<Option<S3>, String> {
    let names = [
        "R2_ACCOUNT_ID",
        "R2_BUCKET",
        "R2_ACCESS_KEY_ID",
        "R2_SECRET_ACCESS_KEY",
    ];
    let endpoint = filled(&get, "R2_ENDPOINT");
    if endpoint.is_none() && names.iter().all(|name| get(name).is_none()) {
        return Ok(None);
    }
    let values = names.map(|name| filled(&get, name));
    let [Some(account), Some(bucket), Some(id), Some(secret)] = values.clone() else {
        let empty = names.iter().zip(&values).filter(|(_, v)| v.is_none());
        let empty: Vec<&str> = empty.map(|(name, _)| *name).collect();
        return Err(format!("{} must be filled in to use R2", empty.join(", ")));
    };
    plain("R2_ACCOUNT_ID", &account)?;
    plain("R2_BUCKET", &bucket)?;
    let endpoint = match endpoint {
        None => format!("https://{account}.r2.cloudflarestorage.com"),
        Some(url) => address("R2_ENDPOINT", &url)?,
    };
    let region = "auto".into();
    Ok(Some(S3::new(endpoint, bucket, Keys { id, secret, region })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(list: &[(&str, &str)]) -> Result<Config, String> {
        Config::read(|name| {
            let found = list.iter().find(|(n, _)| *n == name);
            found.map(|(_, value)| value.to_string())
        })
    }

    fn mistake(list: &[(&str, &str)]) -> String {
        read(list).err().expect("a mistake")
    }

    const DATA: (&str, &str) = ("DATA_DIR", "/data");
    const TOKEN: (&str, &str) = ("OWNER_TOKEN", "a token of at least 32 characters");
    const R2: [(&str, &str); 4] = [
        ("R2_ACCOUNT_ID", "account"),
        ("R2_BUCKET", "map"),
        ("R2_ACCESS_KEY_ID", "k"),
        ("R2_SECRET_ACCESS_KEY", "s"),
    ];

    #[test]
    fn little_is_needed_to_start() {
        let config = read(&[DATA, TOKEN]).unwrap();
        assert_eq!(config.public_url, "http://127.0.0.1:47900");
        assert!(config.r2.is_none());
    }

    #[test]
    fn mistakes_are_named() {
        assert!(mistake(&[TOKEN]).contains("DATA_DIR"));
        assert!(mistake(&[DATA]).contains("OWNER_TOKEN"));
        assert!(mistake(&[DATA, ("OWNER_TOKEN", "")]).contains("OWNER_TOKEN"));
        assert!(mistake(&[DATA, ("OWNER_TOKEN", "short")]).contains("32"));
        for (name, value) in [("PUBLIC_URL", "map.example.org"), ("LISTEN", "0.0.0.0:80")] {
            assert!(mistake(&[DATA, TOKEN, (name, value)]).contains("PUBLIC_URL"));
        }
    }

    #[test]
    fn a_forgotten_setting_of_r2_never_means_a_folder() {
        let with = |r2: &[(&'static str, &'static str)]| [&[DATA, TOKEN][..], r2].concat();
        assert!(read(&with(&R2)).unwrap().r2.is_some());
        for i in 0..4 {
            let mut empty = R2;
            empty[i].1 = " ";
            let said = mistake(&with(&empty));
            assert_eq!(said, format!("{} must be filled in to use R2", R2[i].0));
            let mut absent = R2.to_vec();
            absent.remove(i);
            assert_eq!(mistake(&with(&absent)), said);
        }
        let said = mistake(&with(&R2.map(|(name, _)| (name, ""))));
        assert!(R2.iter().all(|(name, _)| said.contains(name)), "{said}");
        assert!(mistake(&with(&[("R2_ENDPOINT", "https://x")])).contains("R2_BUCKET"));

        let mut wrong = R2;
        wrong[1].1 = "../x";
        assert!(mistake(&with(&wrong)).contains("R2_BUCKET"));
        let endpoint = ("R2_ENDPOINT", "");
        assert!(
            read(&with(&[&R2[..], &[endpoint]].concat()))
                .unwrap()
                .r2
                .is_some()
        );
    }
}
