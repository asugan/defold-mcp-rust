use crate::{Project, V, api::*, changed, json, success};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{ErrorKind, Write as _},
    path::{Component, Path, PathBuf},
    process::Command,
};
use tempfile::NamedTempFile;
use walkdir::WalkDir;

#[derive(Debug)]
pub struct FileError {
    pub code: &'static str,
    pub path: String,
    message: &'static str,
}
impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.message, self.path)
    }
}
impl std::error::Error for FileError {}
pub fn error(code: &'static str, path: &str, message: &'static str) -> anyhow::Error {
    FileError {
        code,
        path: path.into(),
        message,
    }
    .into()
}
pub fn confirm(verified: bool, path: &str) -> Result<()> {
    ensure!(
        verified,
        error(
            "MISSING_CONFIRMATION",
            path,
            "Removal requires confirm: true"
        )
    );
    Ok(())
}
fn binary(path: &Path) -> bool {
    matches!(
        path.extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
            .as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "bmp"
            | "tga"
            | "dds"
            | "wav"
            | "ogg"
            | "mp3"
            | "fbx"
            | "dae"
            | "gltf"
            | "glb"
            | "bin"
            | "zip"
            | "jar"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
    )
}
impl Project {
    // Check every component, including dangling links and the existing prefix of new paths.
    pub fn resolve(&self, name: &str) -> Result<PathBuf> {
        let denied = || {
            error(
                "PATH_TRAVERSAL",
                name,
                "Path outside project or contains symlink",
            )
        };
        ensure!(
            !name.contains('\0'),
            error("INVALID_PATH", name, "Invalid path")
        );
        let path = Path::new(name);
        let rel = if path.is_absolute() {
            path.strip_prefix(&self.root).map_err(|_| denied())?
        } else {
            ensure!(
                !name.starts_with('\\') && name.as_bytes().get(1) != Some(&b':'),
                denied()
            );
            path
        };
        let mut dest = self.root.clone();
        ensure!(dest.canonicalize()? == dest, denied());
        for c in rel.components() {
            match c {
                Component::CurDir => continue,
                Component::Normal(n) => dest.push(n),
                _ => return Err(denied()),
            }
            match dest.symlink_metadata() {
                Ok(m) => ensure!(m.is_dir() || m.is_file(), denied()),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(dest)
    }
    pub fn read(&self, path: &str) -> Result<String> {
        let p = self.resolve(path)?;
        ensure!(
            p.is_file(),
            error("FILE_NOT_FOUND", path, "Expected a regular file")
        );
        ensure!(
            !binary(&p),
            error("BINARY_FILE", path, "Cannot read binary file as text")
        );
        let s = fs::read_to_string(p).with_context(|| format!("Reading {path}"))?;
        ensure!(
            !s.contains('\0'),
            error("BINARY_FILE", path, "Cannot read binary file as text")
        );
        Ok(s)
    }
    pub fn save(&self, name: &str, s: &str, backup: bool, create: bool) -> Result<()> {
        let p = self.resolve(name)?;
        ensure!(p != self.root && !p.is_dir(), "Expected a file path");
        let parent = p.parent().context("No parent directory")?;
        fs::create_dir_all(parent)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(s.as_bytes())?;
        if create {
            tmp.persist_noclobber(p)
                .context("Could not create file without overwriting")?;
            return Ok(());
        }
        if p.exists() {
            if backup {
                let dir = self.resolve(".defold-mcp-backups")?;
                fs::create_dir_all(&dir)?;
                let prefix = format!(
                    "{}__",
                    name.replace(['/', '\\'], "__")
                        .chars()
                        .take(48)
                        .collect::<String>()
                );
                let mut copy = tempfile::Builder::new().prefix(&prefix).tempfile_in(dir)?;
                std::io::copy(&mut fs::File::open(&p)?, &mut copy)?;
                copy.keep()?;
            }
            tmp.as_file().set_permissions(p.metadata()?.permissions())?;
        }
        tmp.persist(p)?;
        Ok(())
    }
    pub fn read_file(&self, path: &str) -> Result<V> {
        let s = self.read(path)?;
        Ok(success(
            json!({"path":path,"contents":s,"size":s.len(),"lineCount":s.split('\n').count()}),
        ))
    }
    pub fn write_file(
        &self,
        path: String,
        content: String,
        backup: bool,
        create: bool,
    ) -> Result<V> {
        self.save(&path, &content, backup, create)?;
        let verb = if create { "Created" } else { "Wrote" };
        let size = content.len();
        Ok(changed(
            json!({"path":path,"size":size}),
            format!("{verb} {path} ({size} bytes)."),
        ))
    }
    pub fn delete(&self, a: Delete) -> Result<V> {
        confirm(a.confirm, &a.path)?;
        let p = self.resolve(&a.path)?;
        ensure!(p != self.root, "Refusing to delete the project root");
        ensure!(p.exists(), error("FILE_NOT_FOUND", &a.path, "Missing file"));
        if p.is_dir() {
            fs::remove_dir_all(&p)?;
        } else {
            fs::remove_file(&p)?;
        }
        Ok(success(json!({"path":p})))
    }
    fn walk(&self, a: &List) -> Result<Vec<(String, bool)>> {
        let base = self.resolve(&a.path)?;
        ensure!(base.is_dir(), "Expected a directory: {}", a.path);
        let mut out = vec![];
        let walk = WalkDir::new(base)
            .follow_root_links(false)
            .sort_by_file_name()
            .min_depth(1)
            .max_depth(if a.recursive { usize::MAX } else { 1 });
        for entry in walk
            .into_iter()
            .filter_entry(|d| a.include_hidden || !d.file_name().to_string_lossy().starts_with('.'))
        {
            let e = entry?;
            let dir = e.file_type().is_dir();
            if !dir && !e.file_type().is_file() {
                continue;
            }
            let rel = e
                .path()
                .strip_prefix(&self.root)?
                .to_str()
                .context("Non UTF-8 project path")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if !dir && let Some(exts) = &a.extensions {
                let ext = format!(
                    ".{}",
                    e.path().extension().unwrap_or_default().to_string_lossy()
                );
                if !exts.iter().any(|x| x.eq_ignore_ascii_case(&ext)) {
                    continue;
                }
            }
            out.push((rel, dir));
        }
        Ok(out)
    }
    pub fn paths(&self) -> Result<Vec<String>> {
        Ok(self
            .walk(&List::default())?
            .into_iter()
            .filter_map(|(p, d)| (!d).then_some(p))
            .collect())
    }
    pub fn list(&self, a: List) -> Result<V> {
        let mut entries = vec![];
        for (rel, dir) in self.walk(&a)? {
            let p = self.root.join(&rel);
            let mut e = json!({"relativePath":rel,"path":p,"type":if dir{"directory"}else{"file"}});
            if !dir {
                e["size"] = json!(p.symlink_metadata()?.len());
            }
            entries.push(e);
        }
        Ok(success(json!({"entries":entries})))
    }
    pub fn search(&self, a: Search) -> Result<V> {
        ensure!(
            (1..=1000).contains(&a.max_results),
            "maxResults must be between 1 and 1000"
        );
        let mut matches = vec![];
        let query = regex::RegexBuilder::new(&regex::escape(&a.query))
            .case_insensitive(!a.case_sensitive)
            .build()?;
        let list = List {
            path: a.path,
            recursive: a.recursive,
            extensions: a.extensions,
            include_hidden: false,
        };
        'outer: for (file, dir) in self.walk(&list)? {
            if dir {
                continue;
            }
            let Ok(s) = self.read(&file) else {
                continue;
            };
            for (i, line) in s.lines().enumerate() {
                if let Some(m) = query.find(line) {
                    let column = 1 + line[..m.start()].encode_utf16().count();
                    matches.push(json!({"file":file,"line":i+1,"column":column,"text":line.trim(),"context":line.trim()}));
                    if matches.len() == a.max_results {
                        break 'outer;
                    }
                }
            }
        }
        Ok(success(json!({"matches":matches})))
    }
    pub fn patch(&self, a: Patch) -> Result<V> {
        let mut s = self.read(&a.path)?;
        let invalid = || error("INVALID_INPUT", &a.path, "Missing patch arguments");
        let new = if a.operation == Operation::DeleteLines {
            ""
        } else {
            a.new_text.as_deref().ok_or_else(invalid)?
        };
        match a.operation {
            Operation::ReplaceLines | Operation::DeleteLines => {
                let start = a.start_line.ok_or_else(invalid)?;
                let end = a.end_line.ok_or_else(invalid)?;
                let mut lines: Vec<_> = s.split('\n').collect();
                ensure!(
                    start > 0 && start <= end && end <= lines.len(),
                    error("PATCH_FAILED", &a.path, "Invalid line range")
                );
                lines.splice(
                    start - 1..end,
                    (a.operation == Operation::ReplaceLines).then_some(new),
                );
                s = lines.join("\n");
            }
            op => {
                let old = a
                    .old_text
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(invalid)?;
                let start = s
                    .find(old)
                    .ok_or_else(|| error("PATCH_FAILED", &a.path, "oldText not found"))?;
                ensure!(
                    s.rfind(old) == Some(start),
                    error("AMBIGUOUS_PATCH", &a.path, "oldText must be unique")
                );
                let end = start + old.len();
                match op {
                    Operation::Replace => s.replace_range(start..end, new),
                    Operation::InsertBefore => s.insert_str(start, &format!("{new}\n")),
                    Operation::InsertAfter => s.insert_str(end, &format!("\n{new}")),
                    _ => unreachable!(),
                }
            }
        }
        self.save(&a.path, &s, true, false)?;
        let op = serde_json::to_value(a.operation)?;
        Ok(changed(
            json!({"path":a.path,"changed":true}),
            format!("Applied {} patch to {}.", op.as_str().unwrap(), a.path),
        ))
    }
    pub fn git(&self) -> V {
        let git = |args: &[&str]| {
            Command::new("git")
                .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
                .args(args)
                .current_dir(&self.root)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        let mut data = json!({"branch":"","modified":[],"staged":[],"untracked":[]});
        let Some(status) = git(&["status", "--porcelain=v1", "-z"]) else {
            let mut v = success(data);
            v["summary"] = json!("Git is not available or this is not a Git repository.");
            return v;
        };
        data["branch"] = json!(
            git(&["rev-parse", "--abbrev-ref", "HEAD"])
                .unwrap_or_default()
                .trim()
        );
        let mut entries = status.split_terminator('\0');
        while let Some(line) = entries.next() {
            let Some(path) = line.get(3..) else {
                continue;
            };
            let status = line.as_bytes();
            if status[0] == b'?' {
                data["untracked"].as_array_mut().unwrap().push(json!(path));
                continue;
            }
            if status[0] != b' ' {
                data["staged"].as_array_mut().unwrap().push(json!(path));
            }
            if status[1] != b' ' {
                data["modified"].as_array_mut().unwrap().push(json!(path));
            }
            if matches!(status[0], b'R' | b'C') {
                entries.next();
            }
        }
        success(data)
    }
}
