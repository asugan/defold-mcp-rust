use anyhow::{Context, Result, bail};
use base64::{Engine, prelude::BASE64_STANDARD};
use clap::Parser;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, model::*, service::RequestContext};
use serde_json::{Value as V, json};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::Mutex;

mod analysis;
mod api;
mod files;
mod game;
mod play;
mod project;
mod resource;
#[cfg(target_os = "linux")]
mod x11;

use api::Call;
use project::Project;
type Request = RequestContext<RoleServer>;

#[derive(Parser)]
#[command(name = "defold-mcp", version, about)]
struct Cli {
    /// Pin this session to a project directory or game.project file.
    #[arg(long, env = "DEFOLD_PROJECT_ROOT")]
    project: Option<PathBuf>,
    /// Defold executable with an adjacent packages/bob.jar.
    #[arg(long, env = "DEFOLD_PATH")]
    defold_path: Option<PathBuf>,
    #[arg(long,env="DEFOLD_MCP_LOG_LEVEL",default_value="info",value_parser=["debug","info","warn","error"])]
    log_level: String,
}

fn success(data: V) -> V {
    json!({"success":true,"data":data})
}
fn changed(data: V, summary: String) -> V {
    json!({"success":true,"changed":true,"data":data,"summary":summary})
}
fn failure(code: &str, message: impl ToString) -> V {
    json!({"success":false,"error":{"code":code,"message":message.to_string()}})
}
fn error_result(e: anyhow::Error) -> V {
    let code = e
        .downcast_ref::<files::FileError>()
        .map_or("TOOL_ERROR", |e| e.code);
    let mut result = failure(code, format!("{e:#}"));
    if let Some(e) = e.downcast_ref::<files::FileError>() {
        result["error"]["path"] = json!(e.path);
    }
    result
}
fn text(result: V) -> CallToolResult {
    let content = vec![ContentBlock::text(result.to_string())];
    if result["success"] == true {
        CallToolResult::success(content)
    } else {
        CallToolResult::error(content)
    }
}

struct Server {
    session: project::Session,
    games: game::Games,
    tools: Vec<Tool>,
    // Serialize read-modify-write operations, including requests for the same file via different paths.
    io: Arc<Mutex<()>>,
    log_level: String,
}
impl Server {
    async fn project_call(&self, call: Call, ctx: &Request) -> Result<V> {
        let p = self.session.current(ctx).await?;
        let guard = self.io.clone().lock_owned().await;
        match call {
            Call::Build(a) => game::build(&p, a).await,
            Call::Run(a) => self.games.run(&p, a).await,
            _ => {
                tokio::task::spawn_blocking(move || {
                    let _guard = guard;
                    p.execute(call)
                })
                .await?
            }
        }
    }
    async fn invoke(&self, name: &str, args: V, ctx: Request) -> Result<CallToolResult> {
        if self.log_level == "debug" {
            eprintln!("Calling {name}");
        }
        let call = match Call::parse(name, args) {
            Ok(c) => c,
            Err(v) => return Ok(text(v)),
        };
        // Process handles outlive project switches and even removal of the project directory.
        let result = match call {
            Call::SetProject(a) => {
                success(json!({"path":self.session.select(&a.path,&ctx).await?}))
            }
            Call::ListProcesses(_) => self.games.list(),
            Call::GetOutput(a) => self.games.output(a.process_id),
            Call::Stop(a) => self.games.stop(a.process_id),
            Call::Screenshot(a) => {
                let png = self.games.screenshot(a.process_id).await?;
                return Ok(CallToolResult::success(vec![ContentBlock::image(
                    BASE64_STANDARD.encode(png),
                    "image/png",
                )]));
            }
            Call::Sequence(a) => self.games.play(a, ctx.ct).await,
            Call::Click(a) => self.games.play(a.into(), ctx.ct).await,
            Call::Key(a) => self.games.play(a.into(), ctx.ct).await,
            Call::Drag(a) => self.games.play(a.into(), ctx.ct).await,
            Call::BuildErrors(a) => success(json!({"diagnostics":game::build_errors(&a.output)})),
            other => self.project_call(other, &ctx).await?,
        };
        Ok(text(result))
    }
}
impl Project {
    fn execute(&self, call: Call) -> Result<V> {
        use Call::*;
        match call {
            GetProject(_) => Ok(success(self.info()?)),
            ListFiles(a) => self.list(a),
            ReadFile(a) => self.read_file(&a.path),
            WriteFile(a) => self.write_file(a.path, a.content, a.backup, false),
            CreateFile(a) => self.write_file(a.path, a.content, a.backup, true),
            DeleteFile(a) => self.delete(a),
            Search(a) => self.search(a),
            Patch(a) => self.patch(a),
            Git(_) => Ok(self.git()),
            ReadCollection(a) => Ok(success(resource::collection(
                &a.path,
                &self.read(&a.path)?,
            )?)),
            CreateCollection(a) => self.create_collection(a),
            AddObject(a) => self.add_object(a),
            RemoveObject(a) => self.remove_object(a),
            CreateGui(a) => self.create_gui(a),
            GuiNode(a) => self.gui_node(a),
            Bindings(_) => Ok(success(json!({"bindings":self.bindings()?}))),
            AddBinding(a) => self.add_binding(a),
            AnalyzeLua(a) => Ok(success(analysis::lua(&self.read(&a.path)?))),
            Validate(a) => self.validate(a.path),
            Dependencies(a) => self.dependencies(&a.path),
            ProjectContext(_) => self.context(false),
            AnalyzeProject(_) => self.context(true),
            _ => bail!("Expected a project tool"),
        }
    }
}
const PROMPTS: [(&str, &str, &str); 3] = [
    (
        "defold_debug_game",
        "Guide for debugging a Defold game.",
        "Inspect defold_project_context. Use defold_build and defold_get_build_errors, read affected files, apply a focused defold_apply_patch and defold_validate. Rebuild, then defold_run with build:false. Check defold_get_process_output and defold_screenshot with its processId. If requested, replay a short defold_play_sequence in the focused game. Compare logs and screenshots. Always defold_stop before rebuilding.",
    ),
    (
        "defold_create_feature",
        "Guide for adding a new feature.",
        "Start with defold_project_context. Identify scripts, collections and input bindings. Use defold_apply_patch for small changes, then defold_validate and defold_build.",
    ),
    (
        "defold_review_project",
        "Guide for reviewing a project.",
        "Use defold_analyze_project to inspect duplicate IDs and missing resources. Review defold_dependencies, defold_analyze_lua and defold_validate diagnostics.",
    ),
];
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("defold-mcp", env!("CARGO_PKG_VERSION")))
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.iter().find(|t| t.name == name).cloned()
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: Request,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.clone()))
    }
    async fn call_tool(
        &self,
        r: CallToolRequestParams,
        ctx: Request,
    ) -> Result<CallToolResponse, ErrorData> {
        let result = self
            .invoke(&r.name, V::Object(r.arguments.unwrap_or_default()), ctx)
            .await
            .unwrap_or_else(|e| text(error_result(e)));
        Ok(result.into())
    }
    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: Request,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(
            [
                ("defold://project", "Defold Project"),
                ("defold://project/tree", "Project Tree"),
            ]
            .into_iter()
            .map(|(uri, name)| Resource::new(uri, name).with_mime_type("application/json"))
            .collect(),
        ))
    }
    async fn read_resource(
        &self,
        r: ReadResourceRequestParams,
        ctx: Request,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let call = match r.uri.as_str() {
            "defold://project" => Call::GetProject(api::Empty {}),
            "defold://project/tree" => Call::ListFiles(api::List::default()),
            _ => return Err(ErrorData::invalid_params("Unknown resource", None)),
        };
        let v = self
            .project_call(call, &ctx)
            .await
            .unwrap_or_else(error_result);
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(v.to_string(), r.uri).with_mime_type("application/json"),
        ])
        .into())
    }
    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: Request,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(
            PROMPTS
                .iter()
                .map(|&(name, d, _)| Prompt::new(name, Some(d), None))
                .collect(),
        ))
    }
    async fn get_prompt(
        &self,
        r: GetPromptRequestParams,
        _: Request,
    ) -> Result<GetPromptResponse, ErrorData> {
        let (_, _, msg) = PROMPTS
            .iter()
            .find(|(name, _, _)| *name == r.name)
            .ok_or_else(|| ErrorData::invalid_params("Unknown prompt", None))?;
        Ok(GetPromptResult::new(vec![PromptMessage::new(
            Role::User,
            ContentBlock::text(*msg),
        )])
        .into())
    }
}
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
fn main() -> Result<()> {
    let args = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(8 * 1024 * 1024)
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(args));
    // Tokio's stdin reader may still be blocked if SIGTERM arrived before pipe EOF.
    runtime.shutdown_timeout(std::time::Duration::from_millis(250));
    result
}

async fn serve(args: Cli) -> Result<()> {
    let games = game::Games::default();
    let server = Server {
        tools: api::catalog(args.project.is_some()),
        session: project::Session::new(args.project, args.defold_path)?,
        games: games.clone(),
        io: Arc::default(),
        log_level: args.log_level,
    };
    let service = server
        .serve(rmcp::transport::stdio())
        .await
        .context("MCP initialization")?;
    let cancel = service.cancellation_token();
    let waiting = service.waiting();
    tokio::pin!(waiting);
    let result = tokio::select! {
        result = &mut waiting => result,
        _ = shutdown_signal() => {
            cancel.cancel();
            waiting.await
        }
    };
    games.close().await;
    result?;
    Ok(())
}
