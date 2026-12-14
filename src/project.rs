use crate::{Request, V, json};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use url::Url;

pub struct Session {
    pinned: Option<PathBuf>,
    selected: Mutex<Option<PathBuf>>,
    editor: Option<PathBuf>,
}
pub struct Project {
    pub root: PathBuf,
    pub editor: Option<PathBuf>,
}
fn valid(dir: &Path) -> Result<bool> {
    match dir.join("game.project").symlink_metadata() {
        Ok(m) => Ok(m.is_file()),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn require(path: &Path) -> Result<PathBuf> {
    ensure!(!path.as_os_str().is_empty(), "Empty project path");
    let abs = std::path::absolute(path)?;
    let dir = if abs.file_name().is_some_and(|s| s == "game.project") {
        abs.parent().unwrap()
    } else {
        &abs
    };
    let dir = dir
        .canonicalize()
        .with_context(|| format!("Invalid project: {}", dir.display()))?;
    ensure!(
        valid(&dir)?,
        "Expected a regular game.project file in {}.",
        dir.display()
    );
    Ok(dir)
}
fn nearest(path: &Path) -> Result<Option<PathBuf>> {
    let path = match path.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    for dir in path.ancestors() {
        if valid(dir)? {
            return Ok(Some(dir.to_owned()));
        }
    }
    Ok(None)
}
// Pi and other pre-SEP-2577 clients still advertise and update workspace roots.
#[allow(deprecated)]
async fn discover(ctx: &Request) -> Result<PathBuf> {
    let mut matches = BTreeSet::new();
    if ctx
        .peer
        .peer_info()
        .is_some_and(|p| p.capabilities.roots.is_some())
    {
        let roots = tokio::time::timeout(Duration::from_secs(3), ctx.peer.list_roots())
            .await
            .context("MCP roots timed out")??;
        for root in roots.roots {
            let url = Url::parse(&root.uri)?;
            if url.scheme() != "file" {
                continue;
            }
            if let Some(path) = nearest(
                &url.to_file_path()
                    .map_err(|_| anyhow::anyhow!("Invalid local root"))?,
            )? {
                matches.insert(path);
            }
        }
    }
    ensure!(
        matches.len() < 2,
        "Multiple Defold projects. Choose one with defold_set_project: {matches:?}"
    );
    if let Some(p) = matches.pop_first() {
        return Ok(p);
    }
    nearest(&env::current_dir()?)?.context("No game.project found in MCP roots, cwd or their parents. Use defold_set_project with a project path.")
}
impl Session {
    pub fn new(pin: Option<PathBuf>, editor: Option<PathBuf>) -> Result<Self> {
        let pinned = pin.as_deref().map(require).transpose()?;
        let editor = editor
            .or_else(|| {
                [
                    "/Applications/Defold.app/Contents/MacOS/Defold",
                    "/usr/local/bin/Defold",
                    "/usr/bin/Defold",
                    r"C:\Program Files\Defold\Defold.exe",
                    r"C:\Program Files (x86)\Defold\Defold.exe",
                ]
                .into_iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
            })
            .and_then(|p| p.canonicalize().ok())
            .filter(|p| p.is_file());
        Ok(Self {
            pinned,
            selected: Mutex::default(),
            editor,
        })
    }
    pub async fn select(&self, path: &str, ctx: &Request) -> Result<PathBuf> {
        ensure!(
            self.pinned.is_none(),
            "Project pinned by --project or DEFOLD_PROJECT_ROOT. Restart without it to switch projects."
        );
        if path == "auto" {
            // Resume discovery even if no project matches yet. Never keep a stale selection.
            *self.selected.lock().unwrap() = None;
            return discover(ctx).await;
        }
        let dir = require(Path::new(path))?;
        *self.selected.lock().unwrap() = Some(dir.clone());
        Ok(dir)
    }
    pub async fn current(&self, ctx: &Request) -> Result<Project> {
        let fixed = self
            .pinned
            .clone()
            .or_else(|| self.selected.lock().unwrap().clone());
        let root = if let Some(p) = fixed {
            ensure!(
                p.canonicalize().is_ok_and(|real| real == p) && valid(&p)?,
                "Selected project is no longer valid: {}",
                p.display()
            );
            p
        } else {
            discover(ctx).await?
        };
        Ok(Project {
            root,
            editor: self.editor.clone(),
        })
    }
}
impl Project {
    pub fn settings(&self) -> Result<V> {
        let mut settings = json!({});
        let mut section = "";
        let ini = fs::read_to_string(self.resolve("game.project")?)?;
        for line in ini.lines().map(str::trim) {
            if line.starts_with([';', '#']) {
                continue;
            }
            if let Some(s) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = s.trim();
                settings[section] = json!({});
            } else if !section.is_empty()
                && let Some((k, v)) = line.split_once('=')
            {
                settings[section][k.trim()] = json!(v.trim());
            }
        }
        Ok(settings)
    }
    pub fn info(&self) -> Result<V> {
        let s = self.settings()?;
        let files = self.paths()?;
        let deps: Vec<_> = (1..=20)
            .filter_map(|i| s["project"][format!("dependencies{i}")].as_str())
            .filter(|d| !d.is_empty())
            .collect();
        let mut info = json!({"path":self.root,"settings":s,"files":files,"dependencies":deps,"defold":{"available":self.editor.is_some(),"platforms":[]}});
        if let Some(editor) = &self.editor {
            info["defold"]["path"] = json!(editor);
        }
        for k in ["display", "input", "render"] {
            info[k] = s.get(k).cloned().unwrap_or_else(|| json!({}));
        }
        for (key, value) in [
            ("name", &s["project"]["title"]),
            ("version", &s["project"]["version"]),
            ("bootstrapCollection", &s["bootstrap"]["main_collection"]),
            ("mainCollection", &s["bootstrap"]["main_collection"]),
        ] {
            if !value.is_null() {
                info[key] = value.clone();
            }
        }
        Ok(info)
    }
}
