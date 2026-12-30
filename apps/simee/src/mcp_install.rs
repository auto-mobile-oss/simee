//! `simee mcp install <client>` and `simee mcp config <client>`: the stdio entry that starts
//! `simee mcp`, written into (or printed for) each MCP client's own config file.
//!
//! The merge touches one entry. Everything else in the file keeps its keys, their order and their
//! values; a file that isn't plain JSON (comments, trailing commas) is refused rather than
//! rewritten. Paths come from [`Host`], so tests name their own home directory and operating system.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

#[derive(Subcommand)]
pub enum McpAction {
    /// Add simee to an MCP client's config file, keeping every other server in it. Refuses to
    /// replace an existing simee entry without `--force`.
    Install {
        #[command(flatten)]
        entry: EntryArgs,
        /// Print the file that would be written and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Replace an existing entry of the same name.
        #[arg(long)]
        force: bool,
    },
    /// Print the config snippet for an MCP client and the file it belongs in.
    Config {
        #[command(flatten)]
        entry: EntryArgs,
    },
}

#[derive(Args)]
pub struct EntryArgs {
    /// The MCP client.
    client: Client,
    /// `user`: the client's per-user file. `project`: the file in the current directory.
    #[arg(long, value_enum, default_value = "user")]
    scope: Scope,
    /// The server's name in the client's config.
    #[arg(long, default_value = "simee")]
    name: String,
    /// Toolsets the server serves (`SIMEE_MCP_TOOLSETS`), e.g. `core,debug`.
    #[arg(long, value_name = "LIST")]
    toolsets: Option<String>,
    /// More environment for the server, `KEY=VALUE` (repeatable).
    #[arg(long, value_name = "KEY=VALUE")]
    env: Vec<String>,
    /// The simee binary the client starts. Default: the path this was run as when that is a
    /// symlink to this binary (a Homebrew `bin/simee` survives `brew upgrade`), else this binary.
    #[arg(long, visible_alias = "bin", value_name = "PATH")]
    command: Option<PathBuf>,
    /// Connect the client to a running `simee mcp --http` at URL instead of starting `simee mcp`
    /// itself (default URL: the server's default address), with its bearer token.
    #[arg(long, value_name = "URL", num_args = 0..=1, default_missing_value = DEFAULT_URL,
        conflicts_with_all = ["toolsets", "env", "command"])]
    http: Option<String>,
    /// With `--http`: the server's token file, whose first token the client sends (default:
    /// `mcp-token` in simee's state directory, as `simee mcp --http` uses; `install` creates it if
    /// it is missing).
    #[arg(long, value_name = "PATH", requires = "http")]
    token_file: Option<PathBuf>,
    /// With `--http`: write a reference to the environment variable VAR, in the client's own syntax,
    /// instead of the token itself. The only way a token goes into a project file, which is often
    /// committed; the client must then be started with VAR set to the token.
    #[arg(long, value_name = "VAR", requires = "http")]
    token_env: Option<String>,
    /// With `--http`: send no token (a server started with `--no-auth`).
    #[arg(long, requires = "http", conflicts_with_all = ["token_file", "token_env"])]
    no_auth: bool,
    /// With `--http`: print the token in `config` and `--dry-run` output. By default they show a
    /// placeholder naming the token file, so the output is safe to share.
    #[arg(long, requires = "http")]
    show_token: bool,
}

/// What `--http` connects to when given no URL: `simee mcp --http`'s default address.
const DEFAULT_URL: &str = "http://127.0.0.1:8377/mcp";

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum Client {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    Vscode,
    Windsurf,
    Codex,
    Gemini,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum Scope {
    User,
    Project,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Os {
    Macos,
    Linux,
    Windows,
}

/// What config paths depend on: the operating system and the directories it names.
pub struct Host {
    pub os: Os,
    pub home: PathBuf,
    /// `%APPDATA%` (Windows).
    pub appdata: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME` (Linux).
    pub xdg_config_home: Option<PathBuf>,
    /// `$CODEX_HOME`: where Codex keeps `config.toml` instead of `~/.codex`.
    pub codex_home: Option<PathBuf>,
    pub cwd: PathBuf,
    /// `simee mcp --http`'s default token file (`None`: no state directory).
    pub token_file: Option<PathBuf>,
    /// `$CLAUDE_CONFIG_DIR`: where Claude Code keeps `.claude.json` instead of the home directory.
    pub claude_config_dir: Option<PathBuf>,
}

impl Host {
    pub fn current() -> Result<Host> {
        let os = if cfg!(target_os = "macos") {
            Os::Macos
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        };
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var(if os == Os::Windows { "USERPROFILE" } else { "HOME" }).context("no home directory: set HOME")?;
        Ok(Host {
            os,
            home,
            appdata: var("APPDATA"),
            xdg_config_home: var("XDG_CONFIG_HOME"),
            codex_home: var("CODEX_HOME"),
            cwd: std::env::current_dir()?,
            token_file: sim_mcp::http::default_token_file().ok(),
            claude_config_dir: var("CLAUDE_CONFIG_DIR"),
        })
    }

    /// Where Devin's tools keep config: `$XDG_CONFIG_HOME` or `~/.config` on macOS and Linux
    /// (not `Library/Application Support`), `%AppData%` on Windows.
    fn devin_config(&self) -> Result<PathBuf> {
        match self.os {
            Os::Windows => self.app_config(),
            _ => Ok(self.xdg_config_home.clone().unwrap_or_else(|| self.home.join(".config"))),
        }
    }

    /// The per-user application config directory (`Code`, `Claude` live under it).
    fn app_config(&self) -> Result<PathBuf> {
        Ok(match self.os {
            Os::Macos => self.home.join("Library/Application Support"),
            Os::Linux => self.xdg_config_home.clone().unwrap_or_else(|| self.home.join(".config")),
            Os::Windows => self.appdata.clone().context("no %APPDATA%")?,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Json { servers_key: &'static str, typed: bool },
    Toml,
}

impl Client {
    fn label(self) -> &'static str {
        match self {
            Client::ClaudeCode => "Claude Code",
            Client::ClaudeDesktop => "Claude Desktop",
            Client::Cursor => "Cursor",
            Client::Vscode => "VS Code",
            Client::Windsurf => "Windsurf",
            Client::Codex => "Codex",
            Client::Gemini => "Gemini CLI",
        }
    }

    fn format(self) -> Format {
        match self {
            Client::Vscode => Format::Json { servers_key: "servers", typed: true },
            Client::ClaudeCode | Client::Cursor => Format::Json { servers_key: "mcpServers", typed: true },
            Client::ClaudeDesktop | Client::Windsurf | Client::Gemini => Format::Json { servers_key: "mcpServers", typed: false },
            Client::Codex => Format::Toml,
        }
    }

    /// Files older builds read the same servers from. `install` also updates one that already
    /// exists, and never creates one.
    pub fn legacy_paths(self, scope: Scope, host: &Host) -> Vec<PathBuf> {
        match (self, scope) {
            (Client::Windsurf, Scope::User) => vec![host.home.join(".codeium/windsurf/mcp_config.json")],
            _ => Vec::new(),
        }
    }

    /// The file the client reads its servers from.
    pub fn config_path(self, scope: Scope, host: &Host) -> Result<PathBuf> {
        let unsupported = |why: &str| bail!("{} has no {why}", self.label());
        Ok(match (self, scope) {
            (Client::ClaudeCode, Scope::User) => host.claude_config_dir.as_ref().unwrap_or(&host.home).join(".claude.json"),
            (Client::ClaudeCode, Scope::Project) => host.cwd.join(".mcp.json"),
            (Client::ClaudeDesktop, Scope::User) => host.app_config()?.join("Claude/claude_desktop_config.json"),
            (Client::Cursor, Scope::User) => host.home.join(".cursor/mcp.json"),
            (Client::Cursor, Scope::Project) => host.cwd.join(".cursor/mcp.json"),
            (Client::Vscode, Scope::User) => host.app_config()?.join("Code/User/mcp.json"),
            (Client::Vscode, Scope::Project) => host.cwd.join(".vscode/mcp.json"),
            (Client::Windsurf, Scope::User) => host.devin_config()?.join("devin/mcp_config.json"),
            (Client::Codex, Scope::User) => host.codex_home.clone().unwrap_or_else(|| host.home.join(".codex")).join("config.toml"),
            (Client::Codex, Scope::Project) => host.cwd.join(".codex/config.toml"),
            (Client::Gemini, Scope::User) => host.home.join(".gemini/settings.json"),
            (Client::Gemini, Scope::Project) => host.cwd.join(".gemini/settings.json"),
            (Client::ClaudeDesktop, Scope::Project) => return unsupported("project config file (use --scope user)"),
            (Client::Windsurf, Scope::Project) => return unsupported("project config file (use --scope user)"),
        })
    }
}

/// The server to start: `command args` with `env`.
#[derive(Debug, PartialEq)]
pub struct Entry {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl Entry {
    fn from_args(a: &EntryArgs) -> Result<Entry> {
        let command = match &a.command {
            Some(p) => p.clone(),
            None => {
                let exe = std::env::current_exe().context("can't find this binary: pass --command")?;
                let argv0 = std::env::args_os().next();
                stable_invocation(&exe, argv0.as_deref(), std::env::var_os("PATH").as_deref()).unwrap_or(exe)
            }
        };
        let command = std::path::absolute(&command).unwrap_or(command);
        let mut env = BTreeMap::new();
        if let Some(list) = &a.toolsets {
            sim_mcp::Toolsets::parse(list).map_err(anyhow::Error::msg).context("--toolsets")?;
            env.insert("SIMEE_MCP_TOOLSETS".to_string(), list.clone());
        }
        for pair in &a.env {
            let (k, v) =
                pair.split_once('=').filter(|(k, _)| !k.is_empty()).with_context(|| format!("--env {pair:?}: expected KEY=VALUE"))?;
            env.insert(k.to_string(), v.to_string());
        }
        Ok(Entry { command: command.to_string_lossy().into_owned(), args: vec!["mcp".to_string()], env })
    }

    fn json(&self, typed: bool) -> J {
        let mut o = Vec::new();
        if typed {
            o.push(("type".to_string(), J::Scalar(Value::from("stdio"))));
        }
        o.push(("command".to_string(), J::Scalar(Value::from(self.command.as_str()))));
        o.push(("args".to_string(), J::Arr(self.args.iter().map(|a| J::Scalar(Value::from(a.as_str()))).collect())));
        if !self.env.is_empty() {
            o.push(("env".to_string(), J::Obj(self.env.iter().map(|(k, v)| (k.clone(), J::Scalar(Value::from(v.as_str())))).collect())));
        }
        J::Obj(o)
    }

    fn toml(&self) -> toml_edit::Table {
        let mut t = toml_edit::Table::new();
        t["command"] = toml_edit::value(self.command.as_str());
        t["args"] = toml_edit::value(self.args.iter().map(String::as_str).collect::<toml_edit::Array>());
        if !self.env.is_empty() {
            let mut env = toml_edit::Table::new();
            for (k, v) in &self.env {
                env[k.as_str()] = toml_edit::value(v.as_str());
            }
            t["env"] = toml_edit::Item::Table(env);
        }
        t
    }
}

/// How a client reaches the server: by starting `simee mcp` (stdio), or at a running
/// `simee mcp --http` (Streamable HTTP).
#[derive(Debug, PartialEq)]
pub enum Server {
    Stdio(Entry),
    Http(Remote),
}

/// A running `simee mcp --http` and how to authenticate to it.
#[derive(Debug, PartialEq)]
pub struct Remote {
    pub url: String,
    pub auth: Auth,
}

#[derive(Debug, PartialEq)]
pub enum Auth {
    /// No `Authorization` header (`simee mcp --http --no-auth`).
    None,
    /// The token itself, written into the client's file. `file` is where it came from: what the
    /// placeholder that stands for it in printed output names.
    Token { token: String, file: PathBuf },
    /// A reference to an environment variable holding the token, in the client's syntax.
    Env(String),
}

/// What a client's file needs for an HTTP server.
struct HttpShape {
    /// `"type": "http"` (clients that read an entry without `type` as stdio).
    typed: bool,
    /// The key the URL goes under.
    url_key: &'static str,
    /// How the client writes a reference to the environment variable `VAR` in a header (`None`: no
    /// documented way).
    env_ref: Option<fn(&str) -> String>,
}

impl Client {
    /// The client's entry for an HTTP server, from each client's MCP documentation (docs/mcp-clients.md).
    fn http_shape(self) -> Result<HttpShape> {
        Ok(match self {
            Client::ClaudeCode => HttpShape { typed: true, url_key: "url", env_ref: Some(|v| format!("${{{v}}}")) },
            Client::Cursor => HttpShape { typed: false, url_key: "url", env_ref: Some(|v| format!("${{env:{v}}}")) },
            Client::Vscode => HttpShape { typed: true, url_key: "url", env_ref: None },
            Client::Windsurf => HttpShape { typed: false, url_key: "serverUrl", env_ref: Some(|v| format!("${{env:{v}}}")) },
            Client::Gemini => HttpShape { typed: false, url_key: "httpUrl", env_ref: Some(|v| format!("${{{v}}}")) },
            // Codex's TOML has keys of its own (`Server::toml`).
            Client::Codex => HttpShape { typed: false, url_key: "url", env_ref: Some(str::to_owned) },
            Client::ClaudeDesktop => bail!(
                "Claude Desktop's claude_desktop_config.json starts local (stdio) servers only; it adds remote servers \
                 in Settings > Connectors instead. Run `simee mcp install claude-desktop` without --http: it starts the \
                 same server over stdio"
            ),
        })
    }
}

/// The `FIRST-LAST` in a URL's authority (`http://host:8377-8387/mcp`), if it has one.
fn url_port_range(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    let ports = authority.rsplit_once(':')?.1;
    (ports.contains('-') && ports.split('-').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))).then_some(ports)
}

impl Remote {
    fn from_args(a: &EntryArgs, url: &str, host: &Host, read_token: bool) -> Result<Remote> {
        let parsed = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"));
        if parsed.is_none_or(|rest| rest.is_empty() || rest.starts_with('/')) {
            bail!("--http {url}: expected an http:// or https:// URL, e.g. {DEFAULT_URL}");
        }
        if let Some(range) = url_port_range(url) {
            bail!(
                "--http {url}: {range} is a port range, and a client's entry holds one fixed URL. Start the server \
                 (it prints the port it bound) and give that URL"
            );
        }
        let auth = if a.no_auth {
            Auth::None
        } else if let Some(var) = &a.token_env {
            let valid = var.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                bail!("--token-env {var:?}: an environment variable name is letters, digits and `_`, not starting with a digit");
            }
            Auth::Env(var.clone())
        } else {
            let file = match &a.token_file {
                Some(f) => std::path::absolute(f).unwrap_or_else(|_| f.clone()),
                None => host.token_file.clone().context(
                    "no state directory for the token file: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR, or pass --token-file",
                )?,
            };
            let token = if read_token {
                sim_mcp::http::ensure_token_file(&file).with_context(|| format!("token file {}", file.display()))?;
                read_first_token(&file)?
            } else {
                match std::fs::symlink_metadata(&file) {
                    Ok(_) => read_first_token(&file)?,
                    // Nothing to read yet: `install` (or `simee mcp --http`) makes it.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => placeholder(&file),
                    Err(e) => return Err(e).with_context(|| format!("token file {}", file.display())),
                }
            };
            Auth::Token { token, file }
        };
        Ok(Remote { url: url.to_string(), auth })
    }

    fn header(&self, client: Client) -> Result<Option<String>> {
        Ok(match &self.auth {
            Auth::None => None,
            Auth::Token { token, .. } => Some(format!("Bearer {token}")),
            Auth::Env(var) => match client.http_shape()?.env_ref {
                Some(reference) => Some(format!("Bearer {}", reference(var))),
                None => bail!(
                    "{} has no documented way to read a header from the environment: install it with --scope user, which \
                     writes the token into your own file (made readable by you only)",
                    client.label()
                ),
            },
        })
    }

    fn json(&self, client: Client) -> Result<J> {
        let shape = client.http_shape()?;
        let mut o = Vec::new();
        if shape.typed {
            o.push(("type".to_string(), J::Scalar(Value::from("http"))));
        }
        o.push((shape.url_key.to_string(), J::Scalar(Value::from(self.url.as_str()))));
        if let Some(header) = self.header(client)? {
            o.push(("headers".to_string(), J::Obj(vec![("Authorization".to_string(), J::Scalar(Value::from(header)))])));
        }
        Ok(J::Obj(o))
    }

    fn toml(&self) -> toml_edit::Table {
        let mut t = toml_edit::Table::new();
        t["url"] = toml_edit::value(self.url.as_str());
        match &self.auth {
            Auth::None => {}
            Auth::Token { token, .. } => {
                let mut headers = toml_edit::InlineTable::new();
                headers.insert("Authorization", format!("Bearer {token}").into());
                t["http_headers"] = toml_edit::value(headers);
            }
            Auth::Env(var) => t["bearer_token_env_var"] = toml_edit::value(var.as_str()),
        }
        t
    }

    /// A warning when the client would send a token in the clear: plain `http://` to a host that
    /// isn't loopback. (`simee mcp --http` itself serves such a bind only with `--insecure-remote`.)
    fn cleartext_warning(&self) -> Option<String> {
        if matches!(self.auth, Auth::None) {
            return None;
        }
        let rest = self.url.strip_prefix("http://")?;
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = match host_port.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or_default(),
            None => host_port.rsplit_once(':').map_or(host_port, |(h, _)| h),
        };
        let loopback = host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
        (!loopback).then(|| {
            format!(
                "warning: {} is plain HTTP to {host}, which isn't this machine: the client will send the bearer token in \
                 the clear. Serve HTTPS (`simee mcp --http ADDR --tls-cert … --tls-key …`) and use an https:// URL, \
                 or keep the server on loopback behind a TLS proxy",
                self.url
            )
        })
    }

    /// The token written into the file, if one is.
    fn token(&self) -> Option<(&str, &Path)> {
        match &self.auth {
            Auth::Token { token, file } => Some((token, file)),
            _ => None,
        }
    }
}

fn read_first_token(file: &Path) -> Result<String> {
    let tokens = sim_mcp::http::read_token_file(file).with_context(|| format!("token file {}", file.display()))?;
    tokens.into_iter().next().with_context(|| format!("token file {}: no token in it", file.display()))
}

/// What printed output shows instead of a token.
fn placeholder(file: &Path) -> String {
    format!("<token from {}>", file.display())
}

impl Server {
    fn json(&self, client: Client, typed: bool) -> Result<J> {
        match self {
            Server::Stdio(e) => Ok(e.json(typed)),
            Server::Http(r) => r.json(client),
        }
    }

    fn toml(&self) -> toml_edit::Table {
        match self {
            Server::Stdio(e) => e.toml(),
            Server::Http(r) => r.toml(),
        }
    }

    fn token(&self) -> Option<(&str, &Path)> {
        match self {
            Server::Http(r) => r.token(),
            Server::Stdio(_) => None,
        }
    }

    /// `text` as it may be printed: the token replaced by a placeholder naming its file, unless
    /// `show` (`--show-token`).
    fn redact(&self, text: &str, show: bool) -> String {
        match self.token() {
            Some((token, file)) if !show => text.replace(token, &placeholder(file)),
            _ => text.to_string(),
        }
    }
}

/// A JSON value that keeps its objects' key order, so a merge doesn't reshuffle the user's file.
#[derive(Clone, Debug, PartialEq)]
enum J {
    Obj(Vec<(String, J)>),
    Arr(Vec<J>),
    Scalar(Value),
}

impl<'de> Deserialize<'de> for J {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<J, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = J;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<J, A::Error> {
                let mut o = Vec::new();
                while let Some(kv) = m.next_entry::<String, J>()? {
                    o.push(kv);
                }
                Ok(J::Obj(o))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<J, A::Error> {
                let mut a = Vec::new();
                while let Some(v) = s.next_element::<J>()? {
                    a.push(v);
                }
                Ok(J::Arr(a))
            }
            fn visit_bool<E>(self, v: bool) -> Result<J, E> {
                Ok(J::Scalar(Value::Bool(v)))
            }
            fn visit_i64<E>(self, v: i64) -> Result<J, E> {
                Ok(J::Scalar(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<J, E> {
                Ok(J::Scalar(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<J, E> {
                Ok(J::Scalar(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)))
            }
            fn visit_str<E>(self, v: &str) -> Result<J, E> {
                Ok(J::Scalar(Value::String(v.to_string())))
            }
            fn visit_unit<E>(self) -> Result<J, E> {
                Ok(J::Scalar(Value::Null))
            }
        }
        d.deserialize_any(V)
    }
}

impl Serialize for J {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            J::Obj(o) => {
                let mut m = s.serialize_map(Some(o.len()))?;
                for (k, v) in o {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
            J::Arr(a) => {
                let mut q = s.serialize_seq(Some(a.len()))?;
                for v in a {
                    q.serialize_element(v)?;
                }
                q.end()
            }
            J::Scalar(v) => v.serialize(s),
        }
    }
}

impl J {
    fn pretty(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("a JSON tree serializes");
        s.push('\n');
        s
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut J> {
        match self {
            J::Obj(o) => o.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// What a merge did to the file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    /// Nothing to write: the entry is already there, the same.
    Unchanged,
    Created,
    Added,
    Replaced,
}

/// `existing` (None: no file) with the entry in. An entry of the same name that differs is an
/// error unless `force`.
pub fn merge(client: Client, existing: Option<&str>, name: &str, server: &Server, force: bool) -> Result<(String, Change)> {
    let blank = existing.is_none_or(|t| t.trim().is_empty());
    match client.format() {
        Format::Json { servers_key, typed } => {
            let mut doc = if blank {
                J::Obj(Vec::new())
            } else {
                serde_json::from_str::<J>(existing.unwrap_or_default()).context(
                    "the file isn't plain JSON (comments and trailing commas aren't read); add the snippet from `simee mcp config` by hand",
                )?
            };
            let J::Obj(top) = &mut doc else { bail!("the file's top level isn't a JSON object") };
            if !top.iter().any(|(k, _)| k == servers_key) {
                top.push((servers_key.to_string(), J::Obj(Vec::new())));
            }
            let new = server.json(client, typed)?;
            let Some(J::Obj(servers)) = doc.get_mut(servers_key) else { bail!("`{servers_key}` in the file isn't a JSON object") };
            let change = match servers.iter_mut().find(|(k, _)| k == name) {
                Some((_, old)) if *old == new => return Ok((existing.unwrap_or_default().to_string(), Change::Unchanged)),
                Some(_) if !force => bail!("`{name}` is already in `{servers_key}` with different settings; pass --force to replace it"),
                Some((_, old)) => {
                    *old = new;
                    Change::Replaced
                }
                None => {
                    servers.push((name.to_string(), new));
                    if blank { Change::Created } else { Change::Added }
                }
            };
            Ok((doc.pretty(), change))
        }
        Format::Toml => {
            let mut doc: toml_edit::DocumentMut =
                if blank { Default::default() } else { existing.unwrap_or_default().parse().context("the file isn't valid TOML")? };
            let servers = doc
                .entry("mcp_servers")
                .or_insert_with(|| {
                    let mut t = toml_edit::Table::new();
                    t.set_implicit(true);
                    toml_edit::Item::Table(t)
                })
                .as_table_mut()
                .context("`mcp_servers` in the file isn't a table")?;
            let new = server.toml();
            let change = match servers.get(name) {
                Some(old) if old.as_table().is_some_and(|t| t.to_string() == new.to_string()) => {
                    return Ok((existing.unwrap_or_default().to_string(), Change::Unchanged));
                }
                Some(_) if !force => bail!("`{name}` is already in `mcp_servers` with different settings; pass --force to replace it"),
                Some(_) => Change::Replaced,
                None if blank => Change::Created,
                None => Change::Added,
            };
            servers.insert(name, toml_edit::Item::Table(new));
            Ok((doc.to_string(), change))
        }
    }
}

/// The snippet `simee mcp config` prints: the whole file for JSON, the table for TOML.
pub fn snippet(client: Client, name: &str, server: &Server) -> Result<String> {
    Ok(match client.format() {
        Format::Json { servers_key, typed } => {
            J::Obj(vec![(servers_key.to_string(), J::Obj(vec![(name.to_string(), server.json(client, typed)?)]))]).pretty()
        }
        Format::Toml => {
            let mut doc = toml_edit::DocumentMut::new();
            let mut servers = toml_edit::Table::new();
            servers.set_implicit(true);
            servers.insert(name, toml_edit::Item::Table(server.toml()));
            doc.insert("mcp_servers", toml_edit::Item::Table(servers));
            doc.to_string()
        }
    })
}

/// The path this program was started by, when that is a symlink that still leads to `exe`.
/// `current_exe` resolves symlinks on Linux, so a Homebrew install would otherwise record its
/// versioned Cellar path, which `brew upgrade` removes. `argv0` without a separator is looked up
/// in `path_var`, the way a shell found it.
fn stable_invocation(exe: &Path, argv0: Option<&std::ffi::OsStr>, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let argv0 = Path::new(argv0?);
    let invoked = if argv0.components().count() > 1 {
        std::path::absolute(argv0).ok()?
    } else {
        std::env::split_paths(path_var?).map(|d| d.join(argv0)).find(|c| c.is_file())?
    };
    let is_link = std::fs::symlink_metadata(&invoked).ok()?.file_type().is_symlink();
    (is_link && std::fs::canonicalize(&invoked).ok()? == std::fs::canonicalize(exe).ok()?).then_some(invoked)
}

/// Where a write to `path` lands: the file itself, or what a symlink there points to. A symlink
/// whose target is missing is refused: renaming over it would replace the link with a file.
fn resolve_target(path: &Path) -> Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path)
            .with_context(|| format!("{} is a symlink to a path that doesn't exist; fix or remove the link", path.display())),
        _ => Ok(path.to_path_buf()),
    }
}

/// What identifies a file's content cheaply: changes when another program rewrites it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
    inode: u64,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let inode = 0;
    Some(Stamp { modified: m.modified().ok(), len: m.len(), inode })
}

/// A file changed between reading it and replacing it.
#[derive(Debug)]
struct Changed;

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the file changed while it was being updated")
    }
}

impl std::error::Error for Changed {}

/// Replaces `target` with `text` in one rename, so a reader never sees half a file, unless the
/// file no longer matches `seen` (what the merge was made from): then [`Changed`]. An existing
/// file's permissions carry over; a new file is private, since its env can hold secrets. With
/// `private` (the text holds a token), an existing file that others could read is made readable
/// by its owner only, and the result says so (true).
fn write_atomic(target: &Path, text: &str, seen: Option<Stamp>, private: bool) -> Result<bool> {
    let dir = target.parent().context("config path has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = target.file_name().context("config path has no file name")?.to_string_lossy();
    let tmp = dir.join(format!(".{name}.simee-{}.tmp", std::process::id()));
    let result = (|| -> Result<bool> {
        let mut f = std::fs::File::create(&tmp)?;
        let tightened = match std::fs::metadata(target) {
            Ok(meta) => {
                let narrowed = if private { owner_only(&meta.permissions()) } else { None };
                let tightened = narrowed.is_some();
                f.set_permissions(narrowed.unwrap_or_else(|| meta.permissions()))?;
                tightened
            }
            #[cfg(unix)]
            Err(_) => {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                false
            }
            #[cfg(not(unix))]
            Err(_) => false,
        };
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        if stamp(target) != seen {
            return Err(Changed.into());
        }
        std::fs::rename(&tmp, target)?;
        Ok(tightened)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.with_context(|| format!("writing {}", target.display()))
}

/// Makes the file at `path` readable by its owner only, if others can read it; says whether it did.
fn narrow_to_owner(path: &Path) -> Result<bool> {
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    match owner_only(&meta.permissions()) {
        Some(narrowed) => {
            std::fs::set_permissions(path, narrowed).with_context(|| format!("making {} private", path.display()))?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// `permissions` narrowed to the owner, when they let group or others in; `None` when they don't,
/// and on Windows, where a file keeps the access list it inherits.
fn owner_only(permissions: &std::fs::Permissions) -> Option<std::fs::Permissions> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = permissions.mode();
        (mode & 0o077 != 0).then(|| std::fs::Permissions::from_mode(mode & 0o700))
    }
    #[cfg(not(unix))]
    {
        let _ = permissions;
        None
    }
}

/// Merges the entry into the client's file and writes it (or, with `dry_run`, describes it). The
/// merge is redone once if another program rewrote the file meanwhile (Claude Code keeps its own
/// state in `~/.claude.json`); a second change is refused. `before_write` runs between the merge
/// and the write: tests change the file there.
fn install_into(
    a: &EntryArgs,
    path: &Path,
    server: &Server,
    dry_run: bool,
    force: bool,
    out: &mut dyn Write,
    before_write: &mut dyn FnMut(),
) -> Result<()> {
    let target = resolve_target(path)?;
    let mut retried = false;
    loop {
        let seen = stamp(&target);
        let existing = read_existing(&target)?;
        let (text, change) = merge(a.client, existing.as_deref(), &a.name, server, force).with_context(|| path.display().to_string())?;
        let name = &a.name;
        let verb = match change {
            Change::Unchanged => String::new(),
            Change::Created => "create".to_string(),
            Change::Added => format!("add `{name}` to"),
            Change::Replaced => format!("replace `{name}` in"),
        };
        if dry_run {
            let shown = if change == Change::Unchanged {
                format!("{} already has `{name}`; nothing to change", path.display())
            } else {
                format!("would {verb} {}:\n{}", path.display(), server.redact(&text, a.show_token))
            };
            writeln!(out, "{}", shown.trim_end())?;
            return Ok(());
        }
        let tightened = if change == Change::Unchanged {
            // Nothing to write, but a token already in a file others can read is exposed all the same.
            server.token().is_some() && narrow_to_owner(&target)?
        } else {
            before_write();
            match write_atomic(&target, &text, seen, server.token().is_some()) {
                Err(e) if e.root_cause().is::<Changed>() && !retried => {
                    retried = true;
                    continue;
                }
                Err(e) if e.root_cause().is::<Changed>() => {
                    bail!(
                        "{} changed again while it was being updated; nothing was written. Close {} and run this again",
                        path.display(),
                        a.client.label()
                    )
                }
                r => r?,
            }
        };
        let done = match change {
            Change::Unchanged => format!("`{name}` already set up in"),
            Change::Created => format!("`{name}` created in"),
            Change::Added => format!("`{name}` added to"),
            Change::Replaced => format!("`{name}` replaced in"),
        };
        let label = a.client.label();
        match server {
            Server::Stdio(_) => writeln!(out, "{label}: {done} {}. Restart {label} to load it.", path.display())?,
            Server::Http(r) => {
                let auth = match &r.auth {
                    Auth::None => "no token".to_string(),
                    Auth::Token { file, .. } => format!("the token from {}", file.display()),
                    Auth::Env(var) => format!("the token from ${var}, which {label} must be started with"),
                };
                writeln!(out, "{label}: {done} {}: {} with {auth}.", path.display(), r.url)?;
                if tightened {
                    writeln!(out, "{}: made readable by you only, since it now holds a bearer token.", path.display())?;
                }
                writeln!(out, "Start the server with `simee mcp --http`, then restart {label}.")?;
            }
        }
        return Ok(());
    }
}

fn read_existing(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The server the arguments name. `read_token`: make the token file if it is missing and read it
/// (`install`); otherwise read it only if it is there (`config`, `--dry-run`, which change nothing).
/// A token is never written into a project file: those are often committed.
fn server_from_args(a: &EntryArgs, host: &Host, read_token: bool) -> Result<Server> {
    let Some(url) = &a.http else { return Ok(Server::Stdio(Entry::from_args(a)?)) };
    // Refused before any token file is touched.
    a.client.http_shape()?;
    if a.scope == Scope::Project && !a.no_auth && a.token_env.is_none() {
        bail!(
            "a project file is often committed, so the token doesn't go in it: pass --token-env VAR to write a reference \
             to an environment variable that holds it, or --scope user"
        );
    }
    let remote = Remote::from_args(a, url, host, read_token)?;
    if let Some(warning) = remote.cleartext_warning() {
        // stderr: `config`'s stdout is the snippet.
        eprintln!("simee mcp: {warning}");
    }
    Ok(Server::Http(remote))
}

/// `out` gets what the command prints; `err` gets its warnings.
pub fn run(action: &McpAction, host: &Host, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    match action {
        McpAction::Config { entry: a } => {
            let path = a.client.config_path(a.scope, host)?;
            let server = server_from_args(a, host, false)?;
            writeln!(out, "# {}: {}", a.client.label(), path.display())?;
            write!(out, "{}", server.redact(&snippet(a.client, &a.name, &server)?, a.show_token))?;
        }
        McpAction::Install { entry: a, dry_run, force } => {
            let path = a.client.config_path(a.scope, host)?;
            let server = server_from_args(a, host, !dry_run)?;
            install_into(a, &path, &server, *dry_run, *force, out, &mut || {})?;
            for old in a.client.legacy_paths(a.scope, host).into_iter().filter(|p| p.is_file()) {
                // The file the client reads now is written; an older one failing is a warning.
                if let Err(e) = install_into(a, &old, &server, *dry_run, *force, out, &mut || {}) {
                    writeln!(err, "{}: warning: left the legacy file {} unchanged: {e:#}", a.client.label(), old.display())?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn a_port_range_in_an_install_url_is_found_and_a_fixed_url_is_not() {
        assert_eq!(url_port_range("http://127.0.0.1:8377-8387/mcp"), Some("8377-8387"));
        assert_eq!(url_port_range("https://box.lan:9000-9001"), Some("9000-9001"));
        assert_eq!(url_port_range("http://127.0.0.1:8377/mcp"), None);
        assert_eq!(url_port_range("http://my-host.lan/mcp"), None);
        assert_eq!(url_port_range("http://my-host:8377/a-b"), None);
    }

    fn host(os: Os) -> Host {
        Host {
            os,
            home: PathBuf::from("/home/u"),
            appdata: Some(PathBuf::from("/appdata")),
            xdg_config_home: None,
            codex_home: None,
            cwd: PathBuf::from("/work"),
            token_file: None,
            claude_config_dir: None,
        }
    }

    fn entry() -> Entry {
        Entry { command: "/bin/simee".into(), args: vec!["mcp".into()], env: BTreeMap::new() }
    }

    fn stdio(e: Entry) -> Server {
        Server::Stdio(e)
    }

    fn stdio_of(e: &Entry) -> Server {
        Server::Stdio(Entry { command: e.command.clone(), args: e.args.clone(), env: e.env.clone() })
    }

    /// A fresh directory under the system temp dir, removed on drop.
    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Dir {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!("simee-mcp-install-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&p).expect("ok");
            Dir(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn host_in(dir: &Dir) -> Host {
        Host {
            os: Os::Linux,
            home: dir.0.join("home"),
            appdata: None,
            xdg_config_home: None,
            codex_home: None,
            cwd: dir.0.join("cwd"),
            token_file: Some(dir.0.join("state/mcp-token")),
            claude_config_dir: None,
        }
    }

    fn args(client: &str, extra: &[&str]) -> McpAction {
        use clap::Parser;
        #[derive(Parser)]
        struct P {
            #[command(subcommand)]
            a: McpAction,
        }
        let cmd: Vec<&str> = ["p", "install", client, "--command", "/bin/simee"].into_iter().chain(extra.iter().copied()).collect();
        P::try_parse_from(cmd).unwrap_or_else(|e| panic!("{e}")).a
    }

    #[test]
    fn paths_per_client_and_os() {
        let p = |c: Client, s, os| c.config_path(s, &host(os)).map(|p| p.to_string_lossy().replace('\\', "/"));
        assert_eq!(p(Client::ClaudeCode, Scope::User, Os::Linux).expect("ok"), "/home/u/.claude.json");
        assert_eq!(p(Client::ClaudeCode, Scope::Project, Os::Linux).expect("ok"), "/work/.mcp.json");
        assert_eq!(
            p(Client::ClaudeDesktop, Scope::User, Os::Macos).expect("ok"),
            "/home/u/Library/Application Support/Claude/claude_desktop_config.json"
        );
        assert_eq!(p(Client::ClaudeDesktop, Scope::User, Os::Linux).expect("ok"), "/home/u/.config/Claude/claude_desktop_config.json");
        assert_eq!(p(Client::ClaudeDesktop, Scope::User, Os::Windows).expect("ok"), "/appdata/Claude/claude_desktop_config.json");
        assert_eq!(p(Client::Cursor, Scope::User, Os::Macos).expect("ok"), "/home/u/.cursor/mcp.json");
        assert_eq!(p(Client::Cursor, Scope::Project, Os::Macos).expect("ok"), "/work/.cursor/mcp.json");
        assert_eq!(p(Client::Vscode, Scope::User, Os::Macos).expect("ok"), "/home/u/Library/Application Support/Code/User/mcp.json");
        assert_eq!(p(Client::Vscode, Scope::User, Os::Linux).expect("ok"), "/home/u/.config/Code/User/mcp.json");
        assert_eq!(p(Client::Vscode, Scope::User, Os::Windows).expect("ok"), "/appdata/Code/User/mcp.json");
        assert_eq!(p(Client::Vscode, Scope::Project, Os::Linux).expect("ok"), "/work/.vscode/mcp.json");
        assert_eq!(p(Client::Windsurf, Scope::User, Os::Macos).expect("ok"), "/home/u/.config/devin/mcp_config.json");
        assert_eq!(p(Client::Windsurf, Scope::User, Os::Linux).expect("ok"), "/home/u/.config/devin/mcp_config.json");
        assert_eq!(p(Client::Windsurf, Scope::User, Os::Windows).expect("ok"), "/appdata/devin/mcp_config.json");
        assert_eq!(p(Client::Codex, Scope::User, Os::Linux).expect("ok"), "/home/u/.codex/config.toml");
        assert_eq!(p(Client::Codex, Scope::Project, Os::Linux).expect("ok"), "/work/.codex/config.toml");
        assert_eq!(p(Client::Gemini, Scope::User, Os::Linux).expect("ok"), "/home/u/.gemini/settings.json");
        assert_eq!(p(Client::Gemini, Scope::Project, Os::Linux).expect("ok"), "/work/.gemini/settings.json");
    }

    #[test]
    fn windsurf_honors_xdg_and_updates_only_an_existing_legacy_file() {
        let mut h = host(Os::Linux);
        h.xdg_config_home = Some(PathBuf::from("/xdg"));
        assert_eq!(Client::Windsurf.config_path(Scope::User, &h).expect("ok"), PathBuf::from("/xdg/devin/mcp_config.json"));
        assert_eq!(Client::Windsurf.legacy_paths(Scope::User, &h), vec![PathBuf::from("/home/u/.codeium/windsurf/mcp_config.json")]);
        assert!(Client::Windsurf.legacy_paths(Scope::Project, &h).is_empty());
        assert!(Client::Cursor.legacy_paths(Scope::User, &h).is_empty());

        let dir = Dir::new();
        let host = host_in(&dir);
        let old = Client::Windsurf.legacy_paths(Scope::User, &host).remove(0);
        let new = Client::Windsurf.config_path(Scope::User, &host).expect("ok");
        let mut out = Vec::new();
        run(&args("windsurf", &[]), &host, &mut out, &mut Vec::new()).expect("ok");
        assert!(new.is_file() && !old.exists(), "no legacy file is created");
        std::fs::create_dir_all(old.parent().expect("dir")).expect("ok");
        std::fs::write(&old, "{}").expect("ok");
        run(&args("windsurf", &[]), &host, &mut out, &mut Vec::new()).expect("ok");
        assert!(std::fs::read_to_string(&old).expect("ok").contains("simee"), "an existing legacy file is updated");
    }

    #[test]
    fn a_legacy_file_failure_after_the_new_file_is_a_warning() {
        let dir = Dir::new();
        let host = host_in(&dir);
        let old = Client::Windsurf.legacy_paths(Scope::User, &host).remove(0);
        let new = Client::Windsurf.config_path(Scope::User, &host).expect("ok");
        std::fs::create_dir_all(old.parent().expect("dir")).expect("ok");
        std::fs::write(&old, "not json").expect("ok");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&args("windsurf", &[]), &host, &mut out, &mut err).expect("legacy failure does not fail the command");
        assert!(new.is_file(), "the new file was written");
        assert_eq!(std::fs::read_to_string(&old).expect("ok"), "not json");
        let text = String::from_utf8(err).expect("utf8");
        assert!(text.contains("warning") && text.contains(&old.display().to_string()), "{text}");
        assert!(!String::from_utf8(out).expect("utf8").contains("warning"), "stdout stays the command's output");
    }

    /// A Windows host as `Host::current` builds it: home is `%USERPROFILE%`, app config `%APPDATA%`.
    fn windows_host() -> Host {
        Host {
            os: Os::Windows,
            home: PathBuf::from("C:/Users/u"),
            appdata: Some(PathBuf::from("C:/Users/u/AppData/Roaming")),
            xdg_config_home: None,
            codex_home: None,
            cwd: PathBuf::from("C:/work"),
            token_file: None,
            claude_config_dir: None,
        }
    }

    #[test]
    fn windows_paths_for_every_client() {
        let norm = |p: PathBuf| p.to_string_lossy().replace('\\', "/");
        let h = windows_host();
        let p = |c: Client, s| norm(c.config_path(s, &h).expect("ok"));
        // %USERPROFILE%-rooted user files.
        assert_eq!(p(Client::ClaudeCode, Scope::User), "C:/Users/u/.claude.json");
        assert_eq!(p(Client::Cursor, Scope::User), "C:/Users/u/.cursor/mcp.json");
        assert_eq!(p(Client::Codex, Scope::User), "C:/Users/u/.codex/config.toml");
        assert_eq!(p(Client::Gemini, Scope::User), "C:/Users/u/.gemini/settings.json");
        // %APPDATA%-rooted user files.
        assert_eq!(p(Client::ClaudeDesktop, Scope::User), "C:/Users/u/AppData/Roaming/Claude/claude_desktop_config.json");
        assert_eq!(p(Client::Vscode, Scope::User), "C:/Users/u/AppData/Roaming/Code/User/mcp.json");
        assert_eq!(p(Client::Windsurf, Scope::User), "C:/Users/u/AppData/Roaming/devin/mcp_config.json");
        // Project files under the working directory.
        assert_eq!(p(Client::ClaudeCode, Scope::Project), "C:/work/.mcp.json");
        assert_eq!(p(Client::Cursor, Scope::Project), "C:/work/.cursor/mcp.json");
        assert_eq!(p(Client::Vscode, Scope::Project), "C:/work/.vscode/mcp.json");
        assert_eq!(p(Client::Codex, Scope::Project), "C:/work/.codex/config.toml");
        assert_eq!(p(Client::Gemini, Scope::Project), "C:/work/.gemini/settings.json");
        // XDG_CONFIG_HOME is a Linux notion; CODEX_HOME still applies.
        let mut h = windows_host();
        h.xdg_config_home = Some(PathBuf::from("C:/xdg"));
        h.codex_home = Some(PathBuf::from("D:/codex"));
        assert_eq!(norm(Client::Vscode.config_path(Scope::User, &h).expect("ok")), "C:/Users/u/AppData/Roaming/Code/User/mcp.json");
        assert_eq!(norm(Client::Codex.config_path(Scope::User, &h).expect("ok")), "D:/codex/config.toml");
        // Cursor, Claude Code and Codex need only the home directory, not %APPDATA%.
        h.appdata = None;
        for c in [Client::Cursor, Client::ClaudeCode, Client::Codex] {
            assert!(c.config_path(Scope::User, &h).is_ok());
        }
    }

    #[test]
    fn xdg_config_home_moves_linux_app_config_and_windows_needs_appdata() {
        let mut h = host(Os::Linux);
        h.xdg_config_home = Some(PathBuf::from("/xdg"));
        assert_eq!(Client::Vscode.config_path(Scope::User, &h).expect("ok"), PathBuf::from("/xdg/Code/User/mcp.json"));
        let mut w = host(Os::Windows);
        w.appdata = None;
        assert!(Client::Vscode.config_path(Scope::User, &w).expect_err("must fail").to_string().contains("APPDATA"));
    }

    #[test]
    fn clients_without_a_project_file_say_so() {
        for c in [Client::ClaudeDesktop, Client::Windsurf] {
            let e = c.config_path(Scope::Project, &host(Os::Linux)).expect_err("must fail").to_string();
            assert!(e.contains("--scope user"), "{e}");
        }
    }

    #[test]
    fn json_merge_keeps_other_servers_and_key_order() {
        let existing = r#"{"zeta": 1, "mcpServers": {"other": {"command": "x", "args": ["a"]}, "alpha": {"url": "http://h"}}, "alpha": [1, 2.5, null, true]}"#;
        let (text, change) = merge(Client::ClaudeDesktop, Some(existing), "simee", &stdio(entry()), false).expect("ok");
        assert_eq!(change, Change::Added);
        let v: Value = serde_json::from_str(&text).expect("ok");
        assert_eq!(v["zeta"], 1);
        assert_eq!(v["alpha"], serde_json::json!([1, 2.5, null, true]));
        assert_eq!(v["mcpServers"]["other"], serde_json::json!({"command": "x", "args": ["a"]}));
        assert_eq!(v["mcpServers"]["alpha"], serde_json::json!({"url": "http://h"}));
        assert_eq!(v["mcpServers"]["simee"], serde_json::json!({"command": "/bin/simee", "args": ["mcp"]}));
        let order = |s: &str| ["zeta", "mcpServers", "\"alpha\": ["].map(|k| s.find(k).expect("ok"));
        assert!(order(&text).windows(2).all(|w| w[0] < w[1]), "top-level order kept:\n{text}");
        assert!(text.find("\"other\"").expect("ok") < text.find("\"simee\"").expect("ok"), "new entry goes last");
    }

    #[test]
    fn each_json_client_uses_its_key_and_shape() {
        let cases = [
            (Client::ClaudeCode, "mcpServers", true),
            (Client::ClaudeDesktop, "mcpServers", false),
            (Client::Cursor, "mcpServers", true),
            (Client::Vscode, "servers", true),
            (Client::Windsurf, "mcpServers", false),
            (Client::Gemini, "mcpServers", false),
        ];
        for (client, key, typed) in cases {
            let (text, change) = merge(client, None, "simee", &stdio(entry()), false).expect("ok");
            assert_eq!(change, Change::Created);
            let v: Value = serde_json::from_str(&text).expect("ok");
            let e = &v[key]["simee"];
            assert_eq!(e["command"], "/bin/simee", "{client:?}");
            assert_eq!(e["args"], serde_json::json!(["mcp"]));
            assert_eq!(e.get("type").is_some(), typed, "{client:?}");
            assert!(text.ends_with("}\n"));
            assert_eq!(snippet(client, "simee", &stdio(entry())).expect("ok"), text, "the snippet is the file a new install writes");
        }
    }

    #[test]
    fn env_and_toolsets_are_written() {
        let a = args("cursor", &["--toolsets", "core,debug", "--env", "A=b=c"]);
        let McpAction::Install { entry: a, .. } = a else { panic!() };
        let e = Entry::from_args(&a).expect("ok");
        assert_eq!(e.env["SIMEE_MCP_TOOLSETS"], "core,debug");
        assert_eq!(e.env["A"], "b=c");
        let (text, _) = merge(Client::Cursor, None, "simee", &Server::Stdio(e), false).expect("ok");
        let v: Value = serde_json::from_str(&text).expect("ok");
        assert_eq!(v["mcpServers"]["simee"]["env"], serde_json::json!({"A": "b=c", "SIMEE_MCP_TOOLSETS": "core,debug"}));
    }

    #[test]
    fn bad_toolsets_and_env_are_refused() {
        for bad in [&["--toolsets", "nonsense"][..], &["--env", "NOEQUALS"], &["--env", "=v"]] {
            let McpAction::Install { entry: a, .. } = args("cursor", bad) else { panic!() };
            assert!(Entry::from_args(&a).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn existing_entry_needs_force_but_an_identical_one_is_a_no_op() {
        let existing = r#"{"mcpServers": {"simee": {"command": "/old/simee", "args": ["mcp"]}, "other": {}}}"#;
        let e = merge(Client::ClaudeDesktop, Some(existing), "simee", &stdio(entry()), false).expect_err("must fail").to_string();
        assert!(e.contains("--force"), "{e}");
        let (text, change) = merge(Client::ClaudeDesktop, Some(existing), "simee", &stdio(entry()), true).expect("ok");
        assert_eq!(change, Change::Replaced);
        let v: Value = serde_json::from_str(&text).expect("ok");
        assert_eq!(v["mcpServers"]["simee"]["command"], "/bin/simee");
        assert!(v["mcpServers"]["other"].is_object());
        let (same, change) = merge(Client::ClaudeDesktop, Some(&text), "simee", &stdio(entry()), false).expect("ok");
        assert_eq!((same, change), (text, Change::Unchanged));
    }

    #[test]
    fn json_that_isnt_plain_or_isnt_an_object_is_refused_untouched() {
        for bad in ["{\"mcpServers\": {} // comment\n}", "[]", "{\"mcpServers\": []}", "{\"mcpServers\": {},}"] {
            assert!(merge(Client::Cursor, Some(bad), "simee", &stdio(entry()), true).is_err(), "{bad}");
        }
        // An empty file is a new one.
        assert_eq!(merge(Client::Cursor, Some("  \n"), "simee", &stdio(entry()), false).expect("ok").1, Change::Created);
    }

    #[test]
    fn toml_merge_keeps_comments_and_other_servers() {
        let existing = "# my config\nmodel = \"x\"\n\n[mcp_servers.other]\ncommand = \"npx\" # keep\nargs = [\"-y\", \"p\"]\n\n[mcp_servers.other.env]\nK = \"v\"\n\n[tui]\nfoo = 1\n";
        let mut e = entry();
        e.env.insert("SIMEE_MCP_TOOLSETS".into(), "all".into());
        let (text, change) = merge(Client::Codex, Some(existing), "simee", &Server::Stdio(e), false).expect("ok");
        assert_eq!(change, Change::Added);
        for kept in ["# my config", "model = \"x\"", "command = \"npx\" # keep", "[mcp_servers.other.env]", "[tui]"] {
            assert!(text.contains(kept), "{kept} lost:\n{text}");
        }
        let v: toml_edit::DocumentMut = text.parse().expect("ok");
        assert_eq!(v["mcp_servers"]["simee"]["command"].as_str(), Some("/bin/simee"));
        assert_eq!(v["mcp_servers"]["simee"]["args"].as_array().expect("ok").len(), 1);
        assert_eq!(v["mcp_servers"]["simee"]["env"]["SIMEE_MCP_TOOLSETS"].as_str(), Some("all"));
        assert_eq!(v["mcp_servers"]["other"]["env"]["K"].as_str(), Some("v"));
    }

    #[test]
    fn toml_force_and_new_file() {
        let (text, change) = merge(Client::Codex, None, "simee", &stdio(entry()), false).expect("ok");
        assert_eq!(change, Change::Created);
        assert!(text.contains("[mcp_servers.simee]"), "{text}");
        assert_eq!(snippet(Client::Codex, "simee", &stdio(entry())).expect("ok"), text);
        let mut other = entry();
        other.command = "/elsewhere".into();
        assert!(
            merge(Client::Codex, Some(&text), "simee", &stdio_of(&other), false).expect_err("must fail").to_string().contains("--force")
        );
        assert_eq!(merge(Client::Codex, Some(&text), "simee", &stdio(entry()), false).expect("ok").1, Change::Unchanged);
        let (forced, change) = merge(Client::Codex, Some(&text), "simee", &stdio_of(&other), true).expect("ok");
        assert_eq!(change, Change::Replaced);
        assert!(forced.contains("/elsewhere") && !forced.contains("/bin/simee"), "{forced}");
        assert!(merge(Client::Codex, Some("[mcp_servers"), "simee", &stdio(entry()), true).is_err());
    }

    /// What `--command /bin/simee` becomes: absolute, so a drive path (`D:\bin\simee`) on Windows.
    fn absolute_command() -> String {
        std::path::absolute("/bin/simee").expect("ok").to_string_lossy().into_owned()
    }

    #[test]
    fn install_writes_and_dry_run_does_not() {
        let command = absolute_command();
        let dir = Dir::new();
        let host = host_in(&dir);
        let path = Client::Cursor.config_path(Scope::User, &host).expect("ok");
        let mut out = Vec::new();
        run(&args("cursor", &["--dry-run"]), &host, &mut out, &mut Vec::new()).expect("ok");
        let shown = String::from_utf8(out).expect("ok");
        assert!(shown.starts_with("would create") && shown.contains(&serde_json::to_string(&command).expect("ok")), "{shown}");
        assert!(!path.exists() && !path.parent().expect("ok").exists(), "dry run wrote nothing");

        run(&args("cursor", &[]), &host, &mut Vec::new(), &mut Vec::new()).expect("ok");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("ok")).expect("ok");
        assert_eq!(v["mcpServers"]["simee"]["command"], command.as_str());
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("ok")).expect("ok").collect();
        assert_eq!(leftovers.len(), 1, "no temp file left");

        // A dry run over an existing file leaves it byte for byte.
        let before = std::fs::read(&path).expect("ok");
        run(&args("cursor", &["--dry-run", "--force", "--toolsets", "all"]), &host, &mut Vec::new(), &mut Vec::new()).expect("ok");
        assert_eq!(std::fs::read(&path).expect("ok"), before);
    }

    #[cfg(unix)]
    #[test]
    fn install_refuses_then_forces_and_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let host = host_in(&dir);
        let path = Client::ClaudeCode.config_path(Scope::User, &host).expect("ok");
        std::fs::create_dir_all(&host.home).expect("ok");
        std::fs::write(&path, r#"{"numStartups": 7, "mcpServers": {"simee": {"command": "/old"}, "keep": {"command": "k"}}}"#).expect("ok");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("ok");

        let before = std::fs::read(&path).expect("ok");
        let e = run(&args("claude-code", &[]), &host, &mut Vec::new(), &mut Vec::new()).expect_err("must fail");
        assert!(format!("{e:#}").contains("--force"), "{e:#}");
        assert_eq!(std::fs::read(&path).expect("ok"), before, "a refusal leaves the file alone");

        run(&args("claude-code", &["--force"]), &host, &mut Vec::new(), &mut Vec::new()).expect("ok");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("ok")).expect("ok");
        assert_eq!(v["numStartups"], 7);
        assert_eq!(v["mcpServers"]["simee"]["command"], "/bin/simee");
        assert_eq!(v["mcpServers"]["keep"]["command"], "k");
        assert_eq!(std::fs::metadata(&path).expect("ok").permissions().mode() & 0o777, 0o640);
    }

    fn install_args(client: &str, extra: &[&str]) -> EntryArgs {
        let McpAction::Install { entry, .. } = args(client, extra) else { panic!() };
        entry
    }

    fn install(a: &EntryArgs, path: &Path, hook: &mut dyn FnMut()) -> Result<String> {
        let mut out = Vec::new();
        install_into(a, path, &stdio(entry()), false, false, &mut out, hook)?;
        Ok(String::from_utf8(out).expect("ok"))
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let fresh = dir.0.join("sub/new.json");
        write_atomic(&fresh, "{}\n", None, false).expect("ok");
        assert_eq!(std::fs::metadata(&fresh).expect("ok").permissions().mode() & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_written_through_and_stays_a_symlink() {
        let dir = Dir::new();
        let real = dir.0.join("dotfiles.json");
        let link = dir.0.join("link.json");
        std::fs::write(&real, r#"{"mcpServers": {"keep": {"command": "k"}}}"#).expect("ok");
        std::os::unix::fs::symlink(&real, &link).expect("ok");
        install(&install_args("cursor", &[]), &link, &mut || {}).expect("ok");
        assert!(std::fs::symlink_metadata(&link).expect("ok").file_type().is_symlink());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&real).expect("ok")).expect("ok");
        assert_eq!(v["mcpServers"]["simee"]["command"], "/bin/simee");
        assert_eq!(v["mcpServers"]["keep"]["command"], "k");
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_refused_and_left_a_symlink() {
        let dir = Dir::new();
        let link = dir.0.join("link.json");
        std::os::unix::fs::symlink(dir.0.join("missing.json"), &link).expect("ok");
        let e = install(&install_args("cursor", &[]), &link, &mut || {}).expect_err("must fail");
        assert!(format!("{e:#}").contains("symlink"), "{e:#}");
        assert!(std::fs::symlink_metadata(&link).expect("ok").file_type().is_symlink());
        assert!(!dir.0.join("missing.json").exists());
    }

    #[test]
    fn a_file_rewritten_during_the_update_is_merged_again() {
        let dir = Dir::new();
        let path = dir.0.join("claude.json");
        std::fs::write(&path, r#"{"numStartups": 1}"#).expect("ok");
        let mut calls = 0;
        let out = install(&install_args("claude-code", &[]), &path, &mut || {
            calls += 1;
            if calls == 1 {
                std::fs::write(&path, r#"{"numStartups": 2, "mcpServers": {"other": {"command": "o"}}}"#).expect("ok");
            }
        })
        .expect("ok");
        assert!(out.contains("added to"), "{out}");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("ok")).expect("ok");
        assert_eq!(v["numStartups"], 2, "the other program's change survives");
        assert_eq!(v["mcpServers"]["other"]["command"], "o");
        assert_eq!(v["mcpServers"]["simee"]["command"], "/bin/simee");
    }

    #[test]
    fn a_file_that_keeps_changing_is_refused_untouched() {
        let dir = Dir::new();
        let path = dir.0.join("claude.json");
        std::fs::write(&path, "{}").expect("ok");
        let mut n = 0;
        let e = install(&install_args("claude-code", &[]), &path, &mut || {
            n += 1;
            std::fs::write(&path, format!("{{\"n\": {n}, \"pad\": \"{}\"}}", "x".repeat(n))).expect("ok");
        })
        .expect_err("must fail");
        assert!(format!("{e:#}").contains("changed again"), "{e:#}");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("ok")).expect("ok");
        assert!(v.get("mcpServers").is_none(), "nothing of ours was written");
        let leftovers = std::fs::read_dir(&dir.0).expect("ok").count();
        assert_eq!(leftovers, 1, "no temp file left");
    }

    #[test]
    fn a_file_created_during_the_update_is_not_overwritten() {
        let dir = Dir::new();
        let path = dir.0.join("new.json");
        let mut calls = 0;
        install(&install_args("cursor", &[]), &path, &mut || {
            calls += 1;
            if calls == 1 {
                std::fs::write(&path, r#"{"mcpServers": {"other": {"command": "o"}}}"#).expect("ok");
            }
        })
        .expect("ok");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("ok")).expect("ok");
        assert_eq!(v["mcpServers"]["other"]["command"], "o");
        assert_eq!(v["mcpServers"]["simee"]["command"], "/bin/simee");
    }

    #[test]
    fn claude_config_dir_moves_the_claude_code_user_file_but_not_the_project_file() {
        let mut h = host(Os::Linux);
        h.claude_config_dir = Some(PathBuf::from("/cfg/claude"));
        assert_eq!(Client::ClaudeCode.config_path(Scope::User, &h).expect("ok"), PathBuf::from("/cfg/claude/.claude.json"));
        assert_eq!(Client::ClaudeCode.config_path(Scope::Project, &h).expect("ok"), PathBuf::from("/work/.mcp.json"));
        assert_eq!(
            Client::ClaudeDesktop.config_path(Scope::User, &h).expect("ok"),
            PathBuf::from("/home/u/.config/Claude/claude_desktop_config.json")
        );
    }

    #[test]
    fn codex_home_moves_the_codex_user_file_but_not_the_project_file() {
        let mut h = host(Os::Linux);
        h.codex_home = Some(PathBuf::from("/opt/codex"));
        assert_eq!(Client::Codex.config_path(Scope::User, &h).expect("ok"), PathBuf::from("/opt/codex/config.toml"));
        assert_eq!(Client::Codex.config_path(Scope::Project, &h).expect("ok"), PathBuf::from("/work/.codex/config.toml"));
        assert_eq!(Client::Codex.config_path(Scope::User, &host(Os::Linux)).expect("ok"), PathBuf::from("/home/u/.codex/config.toml"));
    }

    #[cfg(unix)]
    #[test]
    fn the_invoked_symlink_is_kept_over_its_resolved_target() {
        let dir = Dir::new();
        let cellar = dir.0.join("Cellar/simee/1.0/bin");
        let bin = dir.0.join("bin");
        std::fs::create_dir_all(&cellar).expect("ok");
        std::fs::create_dir_all(&bin).expect("ok");
        let exe = std::fs::canonicalize(&cellar).expect("ok").join("simee");
        std::fs::write(&exe, "x").expect("ok");
        let link = bin.join("simee");
        std::os::unix::fs::symlink(&exe, &link).expect("ok");
        let path = std::env::join_paths([&bin]).expect("ok");
        // By name through PATH, and by a path.
        assert_eq!(stable_invocation(&exe, Some("simee".as_ref()), Some(&path)), Some(link.clone()));
        assert_eq!(stable_invocation(&exe, Some(link.as_os_str()), None), Some(link.clone()));
        // The binary itself, not a link: nothing to prefer. A link to some other binary: ignored.
        assert_eq!(stable_invocation(&exe, Some(exe.as_os_str()), None), None);
        let other = dir.0.join("other");
        std::fs::write(&other, "y").expect("ok");
        let stray = bin.join("stray");
        std::os::unix::fs::symlink(&other, &stray).expect("ok");
        assert_eq!(stable_invocation(&exe, Some(stray.as_os_str()), None), None);
        assert_eq!(stable_invocation(&exe, None, None), None);
    }

    #[test]
    fn messages_name_the_entry_that_was_asked_for() {
        let dir = Dir::new();
        let path = dir.0.join("m.json");
        let a = install_args("cursor", &["--name", "sim-two"]);
        let out = install(&a, &path, &mut || {}).expect("ok");
        assert!(out.contains("`sim-two` created") && !out.contains("`simee`"), "{out}");
        let mut dry = Vec::new();
        install_into(&a, &path, &stdio(entry()), true, false, &mut dry, &mut || {}).expect("ok");
        assert!(String::from_utf8(dry).expect("ok").contains("already has `sim-two`"), "unchanged names its entry");
    }

    #[test]
    fn config_prints_the_path_and_the_snippet() {
        let dir = Dir::new();
        let host = host_in(&dir);
        let McpAction::Install { entry: a, .. } = args("vscode", &["--scope", "project"]) else { panic!() };
        let mut out = Vec::new();
        run(&McpAction::Config { entry: a }, &host, &mut out, &mut Vec::new()).expect("ok");
        let s = String::from_utf8(out).expect("ok");
        assert!(s.starts_with("# VS Code: ") && s.contains(".vscode/mcp.json"), "{s}");
        assert!(s.contains("\"servers\"") && s.contains("\"type\": \"stdio\""), "{s}");
        assert!(!dir.0.join("cwd").exists(), "config writes nothing");
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const URL: &str = "http://127.0.0.1:8377/mcp";

    fn remote(auth: Auth) -> Server {
        Server::Http(Remote { url: URL.into(), auth })
    }

    fn token() -> Auth {
        Auth::Token { token: TOKEN.into(), file: PathBuf::from("/state/mcp-token") }
    }

    /// `simee mcp <action> <client> <extra…>` as clap parses it (no `--command`: it conflicts with `--http`).
    fn parse(action: &str, client: &str, extra: &[&str]) -> Result<McpAction, clap::Error> {
        use clap::Parser;
        #[derive(Parser)]
        struct P {
            #[command(subcommand)]
            a: McpAction,
        }
        P::try_parse_from(["p", action, client].into_iter().chain(extra.iter().copied())).map(|p| p.a)
    }

    fn http(action: &str, client: &str, extra: &[&str]) -> McpAction {
        parse(action, client, extra).unwrap_or_else(|e| panic!("{e}"))
    }

    fn run_out(action: &McpAction, host: &Host) -> Result<String> {
        let mut out = Vec::new();
        run(action, host, &mut out, &mut Vec::new())?;
        Ok(String::from_utf8(out).expect("UTF-8"))
    }

    #[test]
    fn each_client_gets_its_own_http_entry_with_the_token() {
        let cases = [
            (Client::ClaudeCode, "mcpServers", Some("http"), "url"),
            (Client::Cursor, "mcpServers", None, "url"),
            (Client::Vscode, "servers", Some("http"), "url"),
            (Client::Windsurf, "mcpServers", None, "serverUrl"),
            (Client::Gemini, "mcpServers", None, "httpUrl"),
        ];
        for (client, key, ty, url_key) in cases {
            let (text, change) = merge(client, None, "simee", &remote(token()), false).expect("ok");
            assert_eq!(change, Change::Created);
            let v: Value = serde_json::from_str(&text).expect("ok");
            let e = &v[key]["simee"];
            assert_eq!(e.get("type").and_then(Value::as_str), ty, "{client:?}");
            assert_eq!(e[url_key], URL, "{client:?}");
            assert_eq!(e["headers"]["Authorization"], format!("Bearer {TOKEN}"), "{client:?}");
            assert!(e.get("command").is_none() && e.get("args").is_none(), "{client:?}: {e}");
            assert_eq!(snippet(client, "simee", &remote(token())).expect("ok"), text);
        }
        let (text, _) = merge(Client::Codex, None, "simee", &remote(token()), false).expect("ok");
        let v: toml_edit::DocumentMut = text.parse().expect("ok");
        assert_eq!(v["mcp_servers"]["simee"]["url"].as_str(), Some(URL));
        assert_eq!(v["mcp_servers"]["simee"]["http_headers"]["Authorization"].as_str(), Some(format!("Bearer {TOKEN}").as_str()));
        assert!(v["mcp_servers"]["simee"].get("command").is_none(), "{text}");
    }

    #[test]
    fn claude_desktop_has_no_http_entry_and_says_to_use_stdio() {
        let e = merge(Client::ClaudeDesktop, None, "simee", &remote(token()), false).expect_err("must fail").to_string();
        assert!(e.contains("Connectors") && e.contains("without --http"), "{e}");
        let dir = Dir::new();
        let host = host_in(&dir);
        let e = run_out(&http("install", "claude-desktop", &["--http"]), &host).expect_err("must fail").to_string();
        assert!(e.contains("stdio"), "{e}");
        assert!(!dir.0.join("state").exists(), "refused before a token file is made");
    }

    #[test]
    fn a_token_from_the_environment_is_written_in_each_clients_syntax() {
        let env = || remote(Auth::Env("SIMEE_MCP_TOKEN".into()));
        for (client, key, header) in [
            (Client::ClaudeCode, "mcpServers", "Bearer ${SIMEE_MCP_TOKEN}"),
            (Client::Cursor, "mcpServers", "Bearer ${env:SIMEE_MCP_TOKEN}"),
            (Client::Windsurf, "mcpServers", "Bearer ${env:SIMEE_MCP_TOKEN}"),
            (Client::Gemini, "mcpServers", "Bearer ${SIMEE_MCP_TOKEN}"),
        ] {
            let (text, _) = merge(client, None, "simee", &env(), false).expect("ok");
            let v: Value = serde_json::from_str(&text).expect("ok");
            assert_eq!(v[key]["simee"]["headers"]["Authorization"], header, "{client:?}");
        }
        let (text, _) = merge(Client::Codex, None, "simee", &env(), false).expect("ok");
        let v: toml_edit::DocumentMut = text.parse().expect("ok");
        assert_eq!(v["mcp_servers"]["simee"]["bearer_token_env_var"].as_str(), Some("SIMEE_MCP_TOKEN"));
        assert!(v["mcp_servers"]["simee"].get("http_headers").is_none(), "{text}");
        let e = merge(Client::Vscode, None, "simee", &env(), false).expect_err("must fail").to_string();
        assert!(e.contains("--scope user"), "{e}");
    }

    #[test]
    fn no_auth_writes_no_header() {
        let (text, _) = merge(Client::ClaudeCode, None, "simee", &remote(Auth::None), false).expect("ok");
        let v: Value = serde_json::from_str(&text).expect("ok");
        assert_eq!(v["mcpServers"]["simee"], serde_json::json!({"type": "http", "url": URL}));
        let (text, _) = merge(Client::Codex, None, "simee", &remote(Auth::None), false).expect("ok");
        assert!(!text.contains("http_headers") && !text.contains("bearer"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn install_over_http_makes_the_token_file_writes_the_token_and_never_prints_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let host = host_in(&dir);
        let out = run_out(&http("install", "claude-code", &["--http"]), &host).expect("ok");
        let token_file = host.token_file.clone().expect("a token file");
        let token = sim_mcp::http::read_token_file(&token_file).expect("made")[0].clone();
        assert_eq!(std::fs::metadata(&token_file).expect("ok").permissions().mode() & 0o777, 0o600);
        assert!(!out.contains(&token), "the token is never printed: {out}");
        assert!(out.contains(&token_file.display().to_string()) && out.contains("simee mcp --http"), "{out}");
        let path = Client::ClaudeCode.config_path(Scope::User, &host).expect("ok");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("ok")).expect("ok");
        assert_eq!(
            v["mcpServers"]["simee"],
            serde_json::json!({"type": "http", "url": URL, "headers": {"Authorization": format!("Bearer {token}")}})
        );
        assert_eq!(std::fs::metadata(&path).expect("ok").permissions().mode() & 0o777, 0o600);
        // The same token again: nothing to change.
        let again = run_out(&http("install", "claude-code", &["--http"]), &host).expect("ok");
        assert!(again.contains("already set up") && !again.contains(&token), "{again}");
    }

    #[cfg(unix)]
    #[test]
    fn writing_a_token_into_a_file_others_can_read_makes_it_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let host = host_in(&dir);
        let path = Client::Cursor.config_path(Scope::User, &host).expect("ok");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("ok");
        std::fs::write(&path, r#"{"mcpServers": {"other": {"command": "o"}}}"#).expect("ok");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("ok");
        let out = run_out(&http("install", "cursor", &["--http"]), &host).expect("ok");
        assert_eq!(std::fs::metadata(&path).expect("ok").permissions().mode() & 0o777, 0o600);
        assert!(out.contains("readable by you only"), "{out}");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("ok")).expect("ok");
        assert_eq!(v["mcpServers"]["other"]["command"], "o");
        // A stdio entry holds no token: that file keeps its mode.
        let other = dir.0.join("home/.gemini/settings.json");
        std::fs::create_dir_all(other.parent().expect("dir")).expect("ok");
        std::fs::write(&other, "{}").expect("ok");
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o644)).expect("ok");
        run_out(&http("install", "gemini", &["--command", "/bin/simee"]), &host).expect("ok");
        assert_eq!(std::fs::metadata(&other).expect("ok").permissions().mode() & 0o777, 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn config_and_dry_run_show_a_placeholder_unless_asked() {
        let dir = Dir::new();
        let host = host_in(&dir);
        let token_file = host.token_file.clone().expect("a token file");
        sim_mcp::http::ensure_token_file(&token_file).expect("ok");
        let token = sim_mcp::http::read_token_file(&token_file).expect("ok")[0].clone();
        let placeholder = format!("<token from {}>", token_file.display());
        for action in ["config", "install"] {
            let extra: &[&str] = if action == "install" { &["--http", "--dry-run"] } else { &["--http"] };
            let shown = run_out(&http(action, "cursor", extra), &host).expect("ok");
            assert!(shown.contains(&placeholder) && !shown.contains(&token), "{action}: {shown}");
            let with: Vec<&str> = extra.iter().copied().chain(["--show-token"]).collect();
            let shown = run_out(&http(action, "cursor", &with), &host).expect("ok");
            assert!(shown.contains(&format!("Bearer {token}")), "{action}: {shown}");
        }
        assert!(!dir.0.join("home").exists(), "neither wrote a config file");
    }

    #[test]
    fn config_without_a_token_file_makes_none() {
        let dir = Dir::new();
        let host = host_in(&dir);
        let shown = run_out(&http("config", "codex", &["--http", "https://box.lan:8377/mcp"]), &host).expect("ok");
        assert!(shown.contains("url = \"https://box.lan:8377/mcp\"") && shown.contains("<token from "), "{shown}");
        let shown = run_out(&http("install", "gemini", &["--http", "--dry-run"]), &host).expect("ok");
        assert!(shown.contains("would create") && shown.contains("<token from "), "{shown}");
        assert!(!dir.0.join("state").exists(), "a token file is made only by a real install");
    }

    #[test]
    fn a_project_file_gets_a_reference_never_the_token() {
        let dir = Dir::new();
        let host = host_in(&dir);
        let e = run_out(&http("install", "claude-code", &["--http", "--scope", "project"]), &host).expect_err("must fail").to_string();
        assert!(e.contains("--token-env") && e.contains("committed"), "{e}");
        run_out(&http("install", "claude-code", &["--http", "--scope", "project", "--token-env", "SIMEE_MCP_TOKEN"]), &host).expect("ok");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.0.join("cwd/.mcp.json")).expect("ok")).expect("ok");
        assert_eq!(v["mcpServers"]["simee"]["headers"]["Authorization"], "Bearer ${SIMEE_MCP_TOKEN}");
        assert!(!dir.0.join("state").exists(), "no token was read");
        // Without a token there is nothing to keep out of it.
        run_out(&http("install", "cursor", &["--http", "--scope", "project", "--no-auth"]), &host).expect("ok");
    }

    #[test]
    fn http_flags_are_checked() {
        for bad in [
            &["--http", "--toolsets", "core"][..],
            &["--http", "--command", "/bin/simee"],
            &["--http", "--env", "A=b"],
            &["--show-token"],
            &["--token-file", "/t"],
            &["--http", "--no-auth", "--token-env", "T"],
        ] {
            assert!(parse("install", "cursor", bad).is_err(), "{bad:?}");
        }
        let dir = Dir::new();
        let host = host_in(&dir);
        for (extra, says) in [
            (&["--http", "ftp://h/mcp"][..], "http://"),
            (&["--http", "http://"], "http://"),
            (&["--http", "--token-env", "1BAD"], "environment variable"),
            (&["--http", "--token-env", "A-B"], "environment variable"),
        ] {
            let e = run_out(&http("config", "cursor", extra), &host).expect_err("must fail").to_string();
            assert!(e.contains(says), "{extra:?}: {e}");
        }
    }

    #[test]
    fn a_token_sent_over_plain_http_off_this_machine_is_warned_about() {
        let warn = |url: &str, auth: Auth| Remote { url: url.into(), auth }.cleartext_warning();
        for url in ["http://box.lan:8377/mcp", "http://10.0.0.5/mcp", "http://user@box.lan/mcp", "http://[2001:db8::1]:8377/mcp"] {
            let w = warn(url, token()).unwrap_or_else(|| panic!("{url}: no warning"));
            assert!(w.contains("in the clear") && w.contains("https://"), "{w}");
        }
        assert!(warn("http://box.lan/mcp", Auth::Env("T".into())).is_some(), "a referenced token is sent the same way");
        for url in [
            "http://127.0.0.1:8377/mcp",
            "http://localhost:8377/mcp",
            "http://LOCALHOST/mcp",
            "http://[::1]:8377/mcp",
            "http://127.0.0.2/mcp",
            "https://box.lan:8377/mcp",
        ] {
            assert_eq!(warn(url, token()), None, "{url}");
        }
        assert_eq!(warn("http://box.lan/mcp", Auth::None), None, "no token, nothing to leak");
    }

    #[cfg(unix)]
    #[test]
    fn an_entry_already_in_place_still_has_its_file_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let host = host_in(&dir);
        run_out(&http("install", "cursor", &["--http"]), &host).expect("ok");
        let path = Client::Cursor.config_path(Scope::User, &host).expect("ok");
        let before = std::fs::read(&path).expect("ok");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("ok");
        let out = run_out(&http("install", "cursor", &["--http"]), &host).expect("ok");
        assert!(out.contains("already set up") && out.contains("readable by you only"), "{out}");
        assert_eq!(std::fs::metadata(&path).expect("ok").permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).expect("ok"), before, "the content is left alone");
        // A dry run changes nothing, the mode included.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("ok");
        run_out(&http("install", "cursor", &["--http", "--dry-run"]), &host).expect("ok");
        assert_eq!(std::fs::metadata(&path).expect("ok").permissions().mode() & 0o777, 0o644);
    }
}
