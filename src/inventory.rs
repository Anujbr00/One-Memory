//! Local capability metadata shared by HTTP and stdio. Never execute providers,
//! return launch options, or serialize arbitrary configuration values.
use crate::{adapters, paths, registry::Registry};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Scan {
    rows: BTreeMap<(&'static str, String), BTreeSet<String>>,
    warnings: BTreeSet<String>,
}

fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 150
        && s.chars()
            .all(|c| c.is_alphanumeric() || " -_@.:+".contains(c))
}

fn children(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .take(2048)
        .map(|e| e.path())
}

fn read(path: &Path, max: u64) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(max)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn name(path: &Path) -> &str {
    path.file_name().and_then(|s| s.to_str()).unwrap_or("")
}

impl Scan {
    fn add(&mut self, kind: &'static str, key: &str, source: &str) {
        if label(key) {
            self.rows
                .entry((kind, key.into()))
                .or_default()
                .insert(source.into());
        }
    }
    fn config(&mut self, path: PathBuf, source: &str) -> Value {
        if !path.exists() {
            return Value::Null;
        }
        let parsed = read(&path, 4 * 1024 * 1024).and_then(|s| {
            if path.extension().is_some_and(|ext| ext == "toml") {
                toml::from_str::<Value>(&s).ok()
            } else {
                serde_json::from_str(&s).ok()
            }
        });
        parsed.unwrap_or_else(|| {
            self.warnings
                .insert(format!("Could not read {source} configuration"));
            Value::Null
        })
    }
    fn servers(&mut self, servers: &Value, source: &str) {
        for (key, config) in servers.as_object().into_iter().flatten() {
            if !config.is_object() {
                continue;
            }
            if key == "servers" && config.get("command").is_none() && config.get("url").is_none() {
                self.servers(config, source);
                continue;
            }
            let state = if config["enabled"] == false || config["disabled"] == true {
                "disabled"
            } else {
                "configured"
            };
            let transport = if config.get("url").is_some() {
                "remote"
            } else if config.get("command").is_some() {
                "stdio"
            } else {
                "unknown transport"
            };
            self.add("mcp", key, &format!("{source} · {transport} · {state}"))
        }
    }
    fn skills(&mut self, root: &Path, source: &str, depth: usize) {
        for dir in children(root) {
            let manifest = dir.join("SKILL.md");
            if manifest.is_file() {
                let head = read(&manifest, 8192).unwrap_or_default();
                let key = head
                    .lines()
                    .take(30)
                    .find_map(|l| l.strip_prefix("name:"))
                    .map(|s| s.trim().trim_matches(['"', '\'']))
                    .filter(|s| label(s))
                    .unwrap_or(name(&dir));
                self.add("skills", key, source);
            }
            if depth > 0
                && dir.is_dir()
                && !dir.is_symlink()
                && !matches!(name(&dir), "node_modules" | ".git" | "target")
            {
                self.skills(&dir, source, depth - 1);
            }
        }
    }
    fn plugins(&mut self, root: &Path, source: &str, config: &Value) {
        for (key, entry) in config.as_object().into_iter().flatten() {
            let status = if entry == false || entry["enabled"] == false {
                "disabled"
            } else if entry == true || entry["enabled"] == true {
                "enabled"
            } else {
                "configured"
            };
            self.add("plugins", key, &format!("{source} · {status}"));
        }
        for market in children(&root.join("plugins/cache")) {
            for plugin in children(&market) {
                let key = format!("{}@{}", name(&plugin), name(&market));
                if !label(&key) {
                    continue;
                }
                for version in children(&plugin) {
                    if !version.join(".codex-plugin/plugin.json").is_file()
                        && !version.join(".claude-plugin/plugin.json").is_file()
                    {
                        continue;
                    }
                    self.add("plugins", &key, &format!("{source} · cached"));
                    self.skills(
                        &version.join("skills"),
                        &format!("{source} · {} (cached)", name(&plugin)),
                        0,
                    );
                    let mcp = self.config(version.join(".mcp.json"), "Plugin");
                    self.servers(
                        &mcp["mcpServers"],
                        &format!("{source} · {} (cached)", name(&plugin)),
                    );
                }
            }
        }
    }
}

pub fn discover(registry: &Registry, env: paths::Env) -> Value {
    let mut scan = Scan::default();
    let mut tools = Vec::new();
    for t in &registry.tools {
        let detected = t.detect.iter().any(|pat| {
            paths::expand(pat, env, true)
                .ok()
                .flatten()
                .and_then(|p| glob::glob(&p).ok()?.find_map(Result::ok))
                .is_some()
        });
        tools.push(json!({"name":t.name,"id":t.id,"format":t.format,"enabled":t.enabled,"detected":detected,"adapter":adapters::for_format(&t.format).is_some()}));
    }
    if let Ok(home) = paths::home(env) {
        let root = |var: &str, default: &str| {
            env(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(default))
        };
        let codex = root("CODEX_HOME", ".codex");
        let claude = root("CLAUDE_CONFIG_DIR", ".claude");
        let opencode = root("XDG_CONFIG_HOME", ".config").join("opencode");
        let gemini = root("GEMINI_CLI_HOME", "").join(".gemini");
        let c = scan.config(codex.join("config.toml"), "Codex");
        scan.servers(&c["mcp_servers"], "Codex");
        scan.plugins(&codex, "Codex", &c["plugins"]);
        let cc = scan.config(home.join(".claude.json"), "Claude Code");
        scan.servers(&cc["mcpServers"], "Claude Code");
        let settings = scan.config(claude.join("settings.json"), "Claude Code");
        scan.plugins(&claude, "Claude Code", &settings["enabledPlugins"]);
        let installed = scan.config(
            claude.join("plugins/installed_plugins.json"),
            "Claude plugins",
        );
        for (key, _) in installed["plugins"].as_object().into_iter().flatten() {
            scan.add("plugins", key, "Claude Code · installed");
        }
        let g = scan.config(gemini.join("settings.json"), "Gemini CLI");
        scan.servers(&g["mcpServers"], "Gemini CLI");
        let oc = scan.config(opencode.join("opencode.json"), "OpenCode");
        scan.servers(&oc["mcp"], "OpenCode");
        for script in children(&opencode.join("plugins")) {
            if script.extension().is_some_and(|s| s == "js" || s == "ts") {
                scan.add("plugins", name(&script), "OpenCode · local file");
            }
        }
        for (path, source) in [
            (home.join(".agents"), "Shared"),
            (codex, "Codex"),
            (claude, "Claude Code"),
            (opencode, "OpenCode"),
            (gemini, "Gemini CLI"),
        ] {
            scan.skills(&path.join("skills"), source, 2);
        }
    } else {
        scan.warnings.insert("No home directory".into());
    }
    let mut result =
        json!({"mcp":[],"skills":[],"plugins":[],"tools":tools,"warnings":scan.warnings});
    for ((kind, name), sources) in scan.rows {
        result[kind]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":name,"sources":sources}));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_metadata_is_exposed_and_shared_names_are_grouped() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        for folder in [".codex/skills/demo", ".agents/skills/demo"] {
            fs::create_dir_all(home.join(folder)).unwrap();
            fs::write(
                home.join(folder).join("SKILL.md"),
                "---\nname: example\n---\nPRIVATE_BODY",
            )
            .unwrap();
        }
        fs::write(home.join(".codex/config.toml"),"[mcp_servers.reading]\ncommand='PRIVATE_BINARY'\nargs=['PRIVATE_ARGUMENT']\n[plugins.'demo@local']\nenabled=false").unwrap();
        fs::write(home.join(".claude.json"),r#"{"mcpServers":{"reading":{"url":"PRIVATE_URL","headers":{"Authorization":"PRIVATE_AUTH"}}}}"#).unwrap();
        let data = discover(&Registry::builtin().unwrap(), &|k| {
            (k == "HOME").then(|| home.display().to_string())
        });
        assert_eq!(data["skills"].as_array().unwrap().len(), 1);
        assert_eq!(data["skills"][0]["sources"].as_array().unwrap().len(), 2);
        assert_eq!(data["mcp"][0]["sources"].as_array().unwrap().len(), 2);
        assert_eq!(data["plugins"][0]["sources"][0], "Codex · disabled");
        assert!(!data.to_string().contains("PRIVATE_"));
    }
}
