//! `config.toml`. Unknown keys are errors, so a typo never silently does nothing.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::paths::{self, Env};

/// Written by `memoryd init` when there is no config yet.
pub const TEMPLATE: &str = include_str!("../config/config.template.toml");

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub storage: Storage,
    pub privacy: Privacy,
    /// Removed settings, still accepted so that older files load.
    llm: Option<toml::Table>,
    backup: Option<toml::Table>,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub data_dir: Option<String>,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Privacy {
    pub exclude_projects: Vec<String>,
    /// Regular expressions to redact, besides the built-in rules.
    pub redact_patterns: Vec<String>,
    /// Store tool result bodies (redacted, then cut to the first and last
    /// 4 KB). Off by default: bulky, and the likeliest place for planted
    /// instructions.
    pub store_tool_output: bool,
}

impl Config {
    /// Reads `path`. A missing file means all defaults.
    pub fn load(path: &Path) -> Result<Config> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn database_path(&self, env: Env) -> Result<PathBuf> {
        let dir = match &self.storage.data_dir {
            Some(raw) => {
                let dir = paths::expand(raw, env, false)?
                    .with_context(|| format!("storage.data_dir {raw:?} uses an unset variable"))?;
                let dir = PathBuf::from(dir);
                ensure!(
                    dir.is_absolute(),
                    "storage.data_dir must be an absolute path"
                );
                dir
            }
            None => paths::data_dir(env)?,
        };
        Ok(dir.join("memory.db"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        (name == "HOME").then(|| "/h".to_string())
    }

    #[test]
    fn template_is_all_defaults() {
        let config: Config = toml::from_str(TEMPLATE).unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(
            config.database_path(&env).unwrap(),
            Path::new("/h/.local/share/memoryd/memory.db")
        );
    }

    #[test]
    fn reads_every_key() {
        let config: Config = toml::from_str(
            r#"
            [storage]
            data_dir = "~/mem"
            [privacy]
            exclude_projects = ["~/clients/**"]
            redact_patterns = ['ACME-[0-9]+']
            store_tool_output = true
            "#,
        )
        .unwrap();
        assert_eq!(config.privacy.redact_patterns, ["ACME-[0-9]+"]);
        assert!(config.privacy.store_tool_output);
        assert_eq!(
            config.database_path(&env).unwrap(),
            Path::new("/h/mem/memory.db")
        );
    }

    #[test]
    fn files_written_by_earlier_versions_load() {
        let config: Config = toml::from_str(
            "[storage]\n[privacy]\n[llm]\n# base_url = \"\"\n[backup]\nrepo = \"x\"\n",
        )
        .unwrap();
        assert_eq!(config.storage, Storage::default());
    }

    #[test]
    fn rejects_typos_and_bad_values() {
        assert!(toml::from_str::<Config>("[storag]\n").is_err());
        assert!(toml::from_str::<Config>("[privacy]\nredact = []\n").is_err());
        let relative: Config = toml::from_str("[storage]\ndata_dir = \"mem\"\n").unwrap();
        assert!(relative.database_path(&env).is_err());
    }
}
