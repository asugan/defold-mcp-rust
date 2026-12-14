//! One typed registry drives both tools/list and argument decoding.
use crate::{V, failure, play};
use rmcp::model::Tool;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Serialize};

fn tool<T: JsonSchema>(name: &'static str, description: &'static str) -> Tool {
    let mut settings = SchemaSettings::draft07();
    settings.inline_subschemas = true;
    let schema = settings.into_generator().into_root_schema_for::<T>();
    let mut obj = schema.as_object().unwrap().clone();
    obj.remove("$schema");
    obj.remove("title");
    obj.entry("properties")
        .or_insert_with(|| serde_json::json!({}));
    Tool::new(name, description, obj)
}
macro_rules! tools {
    ($($variant:ident($args:ty), $name:literal, $description:literal;)*)=>{
        pub enum Call { $($variant($args),)* }
        pub fn catalog(pinned:bool)->Vec<Tool>{
            let mut tools=vec![$(tool::<$args>($name,$description)),*];
            if pinned {tools.retain(|t|t.name!="defold_set_project");}
            tools
        }
        impl Call {
            pub fn parse(name:&str,args:V)->Result<Self,V>{
                match name {
                    $($name=>serde_path_to_error::deserialize(args).map(Self::$variant),)*
                    _=>return Err(failure("UNKNOWN_TOOL",format!("Unknown tool: {name}"))),
                }.map_err(|e| {
                    if matches!(name,"defold_click"|"defold_key"|"defold_drag"|"defold_play_sequence") {
                        let i=e.path().iter().find_map(|part|match part {serde_path_to_error::Segment::Seq{index}=>Some(*index),_=>None}).unwrap_or(0);
                        play::failed(0,i,0,e.to_string())
                    }else{failure("TOOL_ERROR",e)}
                })
            }
        }
    }
}
tools! {
    GetProject(Empty),"defold_get_project","Get the active project path, settings, engine and files.";
    SetProject(File),"defold_set_project","Select a project directory or game.project for this session. Use path 'auto' to rediscover via roots/cwd.";
    ListFiles(List),"defold_list_files","List project files and directories. Extensions include a dot.";
    ReadFile(File),"defold_read_file","Read a project text file.";
    WriteFile(Write),"defold_write_file","Write a text file with optional backup (default true).";
    CreateFile(Create),"defold_create_file","Create a new text file without overwriting an existing file.";
    DeleteFile(Delete),"defold_delete_file","Remove a file or directory recursively. Requires confirm: true.";
    Search(Search),"defold_search","Search text files for literal text, one match per line.";
    Patch(Patch),"defold_apply_patch","Replace unique text, insert before/after oldText, or edit a 1-based inclusive line range.";
    AnalyzeLua(File),"defold_analyze_lua","Inspect Lua functions, calls, dependencies and syntax.";
    Validate(Validate),"defold_validate","Check Lua syntax and resource references for one file or the project.";
    Dependencies(File),"defold_dependencies","Find direct and reverse resource dependencies.";
    ProjectContext(Empty),"defold_project_context","Summarize project files, bootstrap, inputs and engine availability.";
    AnalyzeProject(Empty),"defold_analyze_project","Summarize project structure, duplicate IDs and missing resources.";
    Build(Build),"defold_build","Build using Bob. Omit platform for host or pass a target like x86_64-linux or js-web.";
    BuildErrors(Output),"defold_get_build_errors","Parse build output into file and line diagnostics.";
    ReadCollection(File),"defold_read_collection","Read game objects in a collection.";
    CreateCollection(Collection),"defold_create_collection","Create an empty collection.";
    AddObject(AddObject),"defold_add_game_object_to_collection","Append an embedded game object to a collection.";
    RemoveObject(RemoveObject),"defold_remove_game_object_from_collection","Remove a game object by id. Requires confirm: true.";
    CreateGui(Gui),"defold_create_gui","Create a GUI resource with an optional script.";
    GuiNode(Node),"defold_create_gui_node","Append a GUI node.";
    Bindings(Empty),"defold_get_input_bindings","Read game input bindings.";
    AddBinding(Binding),"defold_add_input_binding","Add an input binding, e.g. KEY_SPACE -> jump.";
    Run(Run),"defold_run","Build and launch a trusted game via dmengine. Set build:false to reuse a host build. Returns processId and logs.";
    Screenshot(Process),"defold_screenshot","Capture the X11 game window from defold_run as PNG.";
    Click(play::Click),"defold_click","Left click in the focused X11 game. Moves real pointer. Use screenshot pixels from top left.";
    Key(play::Key),"defold_key","Hold a key (e.g. RIGHT, SPACE, A, F1) in the focused X11 game, default 60 ms.";
    Drag(play::Drag),"defold_drag","Drag the real pointer in the focused X11 game. Use screenshot pixels from top left.";
    Sequence(play::Sequence),"defold_play_sequence","Replay up to 64 steps (30s total) in the focused X11 game. Mouse steps move the real pointer; use screenshot pixels from top left.";
    Stop(Process),"defold_stop","Stop a game launched by this session.";
    ListProcesses(Empty),"defold_list_processes","List games launched by this session.";
    GetOutput(Process),"defold_get_process_output","Read current or recent engine logs, exit status and Lua diagnostics.";
    Git(Empty),"defold_git_status","Read Git branch and file status.";
}

macro_rules! args {
    ($($name:ident { $($(#[$attr:meta])* $field:ident:$ty:ty),* $(,)? })*)=>{$(
        #[derive(Deserialize,JsonSchema)]
        #[serde(rename_all="camelCase")]
        pub struct $name { $($(#[$attr])* pub $field:$ty),* }
    )*}
}
fn yes() -> bool {
    true
}
fn dot() -> String {
    ".".into()
}
fn limit() -> usize {
    100
}
fn collection() -> String {
    "new_collection".into()
}
args! {
    Empty{}
    File{path:String}
    List{#[serde(default="dot")] path:String,#[serde(default="yes")] recursive:bool,#[serde(default)] include_hidden:bool,extensions:Option<Vec<String>>}
    Write{path:String,content:String,#[serde(default="yes")] backup:bool}
    Create{path:String,#[serde(default)] content:String,#[serde(default)] backup:bool}
    Delete{path:String,#[serde(default)] confirm:bool}
    Search{query:String,#[serde(default="dot")] path:String,#[serde(default="yes")] recursive:bool,extensions:Option<Vec<String>>,#[serde(default="limit")] #[schemars(range(min=1,max=1000))] max_results:usize,#[serde(default)] case_sensitive:bool}
    Patch{path:String,operation:Operation,old_text:Option<String>,new_text:Option<String>,start_line:Option<usize>,end_line:Option<usize>}
    Validate{path:Option<String>}
    Build{platform:Option<String>,#[serde(default)] configuration:Variant}
    Output{#[serde(default)] output:String}
    Collection{path:String,#[serde(default="collection")] name:String}
    AddObject{collection:String,id:String,#[serde(default)] position:Vector}
    RemoveObject{collection:String,id:String,#[serde(default)] confirm:bool}
    Gui{path:String,script:Option<String>}
    Node{gui:String,id:String,#[serde(default)] r#type:NodeType,#[serde(default)] position:Vector,#[serde(default)] size:Vector,text:Option<String>}
    Binding{action:String,input:String,#[serde(default)] r#type:InputType}
    Run{#[serde(default)] configuration:Engine,#[serde(default="yes")] build:bool}
    Process{process_id:std::num::NonZeroU32}
}
impl Default for List {
    fn default() -> Self {
        Self {
            path: dot(),
            recursive: true,
            include_hidden: false,
            extensions: None,
        }
    }
}
#[derive(Default, Deserialize, Serialize, JsonSchema)]
pub struct Vector {
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub z: Option<f64>,
}
#[derive(Deserialize, Serialize, JsonSchema, PartialEq, Copy, Clone)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Replace,
    InsertBefore,
    InsertAfter,
    ReplaceLines,
    DeleteLines,
}
macro_rules! options {
    ($($name:ident{$first:ident $(,$other:ident)*})*)=>{$(
        #[derive(Default,Copy,Clone,PartialEq,Deserialize,Serialize,JsonSchema)]
        #[serde(rename_all="lowercase")]
        pub enum $name{#[default] $first,$($other),*}
        impl $name {
            pub fn label(self) -> String {
                match self {
                    Self::$first => stringify!($first),
                    $(Self::$other => stringify!($other)),*
                }.to_ascii_lowercase()
            }
        }
    )*}
}
options! {
    NodeType{Box,Text,Pie,Template,Particlefx}
    InputType{Key,Mouse,Gamepad,Touch,Text}
    Variant{Debug,Release,Headless}
}

#[derive(Default, Copy, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Debug,
    Release,
}
