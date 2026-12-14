use crate::{
    Project, V,
    api::{Build, Engine, Run, Variant},
    failure, json, success,
};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use regex::Regex;
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io,
    num::NonZeroU32,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

pub fn build_errors(output: &str) -> Vec<V> {
    static LOCATION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([^\s:]+\.\w+):(\d+)(?::(\d+))?\s*:\s*(.+)").unwrap());
    output.lines().filter_map(|line| {
        let m = LOCATION.captures(line)?;
        let message = m[4].trim();
        let lower = message.to_lowercase();
        let severity = if ["error", "failed", "exception"].iter().any(|v| lower.contains(v)) {
            "error"
        } else if lower.contains("warning") {
            "warning"
        } else {
            "info"
        };
        let mut d = json!({"file":m[1],"line":m[2].parse::<u64>().ok()?,"message":message,"severity":severity});
        if let Some(c) = m.get(3) {
            d["column"] = json!(c.as_str().parse::<u64>().ok()?);
        }
        Some(d)
    }).collect()
}
fn runtime_errors(output: &str) -> Vec<V> {
    static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(.+?\.(?:lua|script|gui_script|render_script)):(\d+):\s*(.*)$").unwrap()
    });
    output
        .lines()
        .filter_map(|line| {
            let (level, rest) = line.split_once(':')?;
            let severity = match level {
                "WARNING" => "warning",
                "ERROR" | "FATAL" => "error",
                _ => return None,
            };
            let (source, message) = rest.split_once(':')?;
            let message = message.trim();
            let mut d = json!({"severity":severity,"message":format!("{source}: {message}")});
            if let Some(m) = LOCATION.captures(message) {
                d["file"] = json!(m[1]);
                d["line"] = json!(m[2].parse::<u64>().ok()?);
                d["message"] = json!(format!("{source}: {}", &m[3]));
            }
            Some(d)
        })
        .collect()
}
fn jar(p: &Project) -> Result<PathBuf> {
    let packages = p
        .editor
        .as_ref()
        .context("Defold was not detected. Set DEFOLD_PATH or pass --defold-path.")?
        .parent()
        .context("No editor directory")?
        .join("packages");
    let jar = packages.join("bob.jar");
    ensure!(jar.is_file(), "Missing {}", jar.display());
    Ok(jar)
}
fn java(jar: &Path) -> PathBuf {
    let bin = if cfg!(windows) { "java.exe" } else { "java" };
    // Use the editor's JDK first; the system Java may be too old for this Bob.
    if let Ok(entries) = fs::read_dir(jar.parent().unwrap()) {
        for entry in entries.flatten() {
            let p = entry.path().join("bin").join(bin);
            if entry.file_name().to_string_lossy().starts_with("jdk-") && p.is_file() {
                return p;
            }
        }
    }
    bin.into()
}
async fn bob(p: &Project, a: &Build) -> Result<std::process::Output> {
    let jar = jar(p)?;
    p.resolve("build/default")?;
    let mut cmd = Command::new(java(&jar));
    cmd.current_dir(&p.root)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .arg("-jar")
        .arg(jar)
        .args(["build", "--root"])
        .arg(&p.root);
    if let Some(platform) = &a.platform {
        let platform = platform.trim();
        ensure!(
            !platform.is_empty() && !platform.starts_with('-'),
            "Invalid Bob platform"
        );
        cmd.args(["--platform", platform]);
    }
    Ok(cmd
        .arg("--variant")
        .arg(a.configuration.label())
        .output()
        .await?)
}
pub async fn build(p: &Project, a: Build) -> Result<V> {
    let start = Instant::now();
    let (code, stdout, stderr, diagnostics) = match bob(p, &a).await {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let errors = build_errors(&format!("{stdout}\n{stderr}"));
            (out.status.code().unwrap_or(1), stdout, stderr, errors)
        }
        Err(e) => (
            1,
            String::new(),
            e.to_string(),
            vec![json!({"severity":"error","message":e.to_string()})],
        ),
    };
    let ms = start.elapsed().as_millis();
    let mut data = json!({"exitCode":code,"stdout":stdout,"stderr":stderr,"durationMs":ms,"diagnostics":diagnostics});
    if jar(p).is_ok() {
        data["outputLocation"] = json!(p.root.join("build/default"));
    }
    let summary = if code == 0 {
        format!("Build completed in {ms}ms.")
    } else {
        format!("Build failed with exit code {code}.")
    };
    Ok(json!({"success":code==0,"data":data,"summary":summary,"diagnostics":diagnostics}))
}
fn extract(jar: PathBuf, variant: Engine) -> Result<(tempfile::TempDir, PathBuf)> {
    let target = match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => "x86_64-linux",
        ("x86_64", "macos") => "x86_64-macos",
        ("aarch64", "macos") => "arm64-macos",
        ("x86_64", "windows") => "x86_64-win32",
        _ => anyhow::bail!("No stock dmengine for this host"),
    };
    let suffix = if variant == Engine::Release {
        "_release"
    } else {
        ""
    };
    let name = format!("dmengine{suffix}{}", std::env::consts::EXE_SUFFIX);
    let dir = tempfile::Builder::new()
        .prefix("defold-mcp-engine-")
        .tempdir()?;
    let engine = dir.path().join(&name);
    // Extract only the matching fixed entry, never a project-supplied executable.
    let mut zip = zip::ZipArchive::new(File::open(jar)?)?;
    let mut entry = zip.by_name(&format!("libexec/{target}/{name}"))?;
    io::copy(&mut entry, &mut File::create_new(&engine)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
    }
    Ok((dir, engine))
}

#[derive(Clone, Default)]
pub struct Games(Arc<Mutex<Registry>>);
#[derive(Default)]
struct Registry {
    active: HashMap<u32, Arc<Game>>,
    finished: VecDeque<(u32, V)>,
    closed: bool,
}
pub struct Game {
    info: V,
    log: Mutex<VecDeque<u8>>,
    pub stop: CancellationToken,
    done: CancellationToken,
    pub input: Arc<tokio::sync::Mutex<()>>,
}
impl Game {
    async fn drain(self: Arc<Self>, mut pipe: impl AsyncRead + Unpin) {
        let mut buf = [0; 8192];
        while let Ok(n) = pipe.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let mut log = self.log.lock().unwrap();
            log.extend(&buf[..n]);
            let drop = log.len().saturating_sub(256 * 1024);
            log.drain(..drop);
        }
    }
    fn snapshot(&self, output: bool) -> V {
        let mut info = self.info.clone();
        if self.stop.is_cancelled() {
            info["status"] = json!("stopping");
        }
        if output {
            info["output"] = json!(String::from_utf8_lossy(
                self.log.lock().unwrap().make_contiguous()
            ));
        }
        info
    }
}
pub fn unknown(pid: u32) -> V {
    failure(
        "PROCESS_NOT_FOUND",
        format!("No matching game for PID {pid} in this session."),
    )
}
impl Games {
    pub fn live(&self, id: u32) -> Option<Arc<Game>> {
        self.0
            .lock()
            .unwrap()
            .active
            .get(&id)
            .filter(|g| !g.stop.is_cancelled())
            .cloned()
    }
    pub fn list(&self) -> V {
        success(
            json!({"processes":self.0.lock().unwrap().active.values().map(|g|g.snapshot(false)).collect::<Vec<_>>()}),
        )
    }
    pub fn stop(&self, id: NonZeroU32) -> V {
        let id = id.get();
        let registry = self.0.lock().unwrap();
        let Some(g) = registry.active.get(&id).filter(|g| !g.stop.is_cancelled()) else {
            return unknown(id);
        };
        g.stop.cancel();
        json!({"success":true,"data":{"processId":id,"stopped":true},"summary":format!("Stopping game {id}.")})
    }
    pub fn output(&self, id: NonZeroU32) -> V {
        let id = id.get();
        let data = {
            let r = self.0.lock().unwrap();
            r.active.get(&id).map(|g| g.snapshot(true)).or_else(|| {
                r.finished
                    .iter()
                    .find(|(pid, _)| *pid == id)
                    .map(|(_, data)| data.clone())
            })
        };
        let Some(data) = data else {
            return unknown(id);
        };
        json!({"success":true,"diagnostics":runtime_errors(data["output"].as_str().unwrap_or_default()),"data":data})
    }
    pub async fn run(&self, p: &Project, a: Run) -> Result<V> {
        if p.editor.is_none() {
            return Ok(failure(
                "DEFOLD_NOT_FOUND",
                "Defold was not detected. Set DEFOLD_PATH or pass --defold-path.",
            ));
        }
        if a.build {
            let configuration = if a.configuration == Engine::Release {
                Variant::Release
            } else {
                Variant::Debug
            };
            let result = build(
                p,
                Build {
                    configuration,
                    platform: None,
                },
            )
            .await?;
            if result["success"] != true {
                let mut e = failure(
                    "BUILD_FAILED",
                    format!(
                        "{}\n{}",
                        result["data"]["stdout"].as_str().unwrap_or_default(),
                        result["data"]["stderr"].as_str().unwrap_or_default()
                    )
                    .trim(),
                );
                e["diagnostics"] = result["diagnostics"].clone();
                return Ok(e);
            }
        }
        let project = p.resolve("build/default/game.projectc")?;
        ensure!(
            project.is_file(),
            "Missing build/default/game.projectc. Run defold_build or set build: true."
        );
        let jar = jar(p)?;
        let (dir, engine) =
            tokio::task::spawn_blocking(move || extract(jar, a.configuration)).await??;
        let mut child = Command::new(&engine)
            .arg(project)
            .current_dir(&p.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let pid = child.id().context("Expected game PID")?;
        let info = json!({"processId":pid,"command":engine,"projectRoot":p.root,"startTime":Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true),"status":"running"});
        let game = Arc::new(Game {
            info,
            log: Mutex::default(),
            stop: CancellationToken::new(),
            done: CancellationToken::new(),
            input: Arc::default(),
        });
        {
            let mut r = self.0.lock().unwrap();
            ensure!(
                !r.closed && !r.active.contains_key(&pid),
                "Cannot register game"
            );
            r.finished.retain(|(id, _)| *id != pid);
            r.active.insert(pid, game.clone());
        }
        let out = tokio::spawn(game.clone().drain(child.stdout.take().unwrap()));
        let err = tokio::spawn(game.clone().drain(child.stderr.take().unwrap()));
        let games = self.clone();
        // Keep the kernel handle tied to this child, never signal a client-supplied PID.
        #[cfg(target_os = "linux")]
        let pidfd = rustix::process::Pid::from_raw(pid as i32).and_then(|id| {
            rustix::process::pidfd_open(id, rustix::process::PidfdFlags::empty()).ok()
        });
        tokio::spawn(async move {
            let status = tokio::select! {
                s = child.wait() => s,
                _ = game.stop.cancelled() => {
                    #[cfg(target_os = "linux")]
                    if let Some(fd) = pidfd {
                        use rustix::process::{Signal, pidfd_send_signal};
                        if pidfd_send_signal(fd, Signal::TERM).is_ok() {
                            let _ = timeout(Duration::from_secs(2), child.wait()).await;
                        }
                    }
                    if child.id().is_some() { let _ = child.start_kill(); }
                    child.wait().await
                }
            }
            .ok();
            game.stop.cancel();
            let _ = tokio::join!(out, err);
            let mut data = game.snapshot(true);
            data["status"] = json!("exited");
            data["exitCode"] = json!(status.and_then(|s| s.code()));
            data["signal"] = V::Null;
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = status.and_then(|s| s.signal()) {
                    data["signal"] = json!(match sig {
                        9 => "SIGKILL".into(),
                        15 => "SIGTERM".into(),
                        _ => sig.to_string(),
                    });
                }
            }
            drop(dir);
            let mut r = games.0.lock().unwrap();
            r.active.remove(&pid);
            r.finished.push_back((pid, data));
            if r.finished.len() > 10 {
                r.finished.pop_front();
            }
            game.done.cancel();
        });
        sleep(Duration::from_millis(500)).await;
        let mut v = self.output(NonZeroU32::new(pid).unwrap());
        if v["data"]["status"] == "exited" && v["data"]["exitCode"] != 0 {
            v["success"] = json!(false);
            v["error"] = json!({"code":"RUNTIME_FAILED","message":"dmengine exited during startup. See data.output."});
        }
        v["summary"] = json!(format!(
            "dmengine {} (PID {pid}).",
            v["data"]["status"].as_str().unwrap_or("unknown")
        ));
        Ok(v)
    }
    pub async fn close(&self) {
        let games = {
            let mut r = self.0.lock().unwrap();
            r.closed = true;
            r.active.values().cloned().collect::<Vec<_>>()
        };
        for game in &games {
            game.stop.cancel();
        }
        let _ = timeout(Duration::from_secs(4), async {
            for g in games {
                g.done.cancelled().await;
            }
        })
        .await;
    }
}
