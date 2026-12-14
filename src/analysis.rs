use crate::{Project, V, json, resource::Field, success};
use anyhow::Result;
use full_moon::{
    LuaVersion,
    tokenizer::{Lexer, LexerResult, TokenKind},
};
use std::{collections::HashSet, path::Path};

fn syntax(errors: &[full_moon::Error]) -> Vec<V> {
    errors.iter().map(|e| {
        let p = e.range().0;
        json!({"severity":"error","message":e.error_message(),"line":p.line(),"column":p.character()})
    }).collect()
}
// Use syntax tokens, not a per-line regex: comments, literal text and multiline calls stay distinct.
pub fn lua(s: &str) -> V {
    let parsed = full_moon::parse_fallible(s, LuaVersion::luajit());
    // AST node iteration groups opening/closing delimiters. Use lexical order for call arguments.
    let raw = match Lexer::new(s, LuaVersion::luajit()).collect() {
        LexerResult::Ok(t) | LexerResult::Recovered(t, _) => t,
        LexerResult::Fatal(_) => vec![],
    };
    let tokens: Vec<_> = raw
        .into_iter()
        .filter(|t| {
            matches!(
                t.token_kind(),
                TokenKind::Identifier
                    | TokenKind::Symbol
                    | TokenKind::StringLiteral
                    | TokenKind::Number
            )
        })
        .map(|t| (t.token_kind(), t.to_string()))
        .collect();
    let token = |i: usize| tokens.get(i).map_or("", |t| t.1.as_str());
    let ident = |i: usize| tokens.get(i).is_some_and(|t| t.0 == TokenKind::Identifier);
    let string = |i: usize| {
        tokens
            .get(i)
            .filter(|t| t.0 == TokenKind::StringLiteral)
            .map(|t| t.1.trim_matches(['\'', '"']))
    };
    let mut data = json!({
        "functions": [], "localVariables": [], "requires": [], "msgPosts": [],
        "goCalls": [], "factoryCalls": [], "collectionProxyCalls": [],
        "resourceReferences": [], "onMessageHandlers": [], "syntaxIssues": syntax(parsed.errors())
    });
    let mut seen = HashSet::new();
    let mut add = |key: &'static str, value: &str| {
        if seen.insert((key, value.to_owned())) {
            data[key].as_array_mut().unwrap().push(json!(value));
        }
    };
    for i in 0..tokens.len() {
        match token(i) {
            "function" if ident(i + 1) => {
                let mut name = token(i + 1).to_string();
                let mut k = i + 2;
                while matches!(token(k), "." | ":") && ident(k + 1) {
                    name.push_str(token(k));
                    name.push_str(token(k + 1));
                    k += 2;
                }
                add("functions", &name);
                if name == "on_message" {
                    add("onMessageHandlers", &name);
                }
            }
            "local" => {
                let mut k = i + 1;
                while ident(k) {
                    add("localVariables", token(k));
                    if token(k + 1) != "," {
                        break;
                    }
                    k += 2;
                }
            }
            op @ ("require" | "hash") => {
                if let Some(v) = string(i + 1 + usize::from(token(i + 1) == "(")) {
                    add(
                        if op == "hash" {
                            "resourceReferences"
                        } else {
                            "requires"
                        },
                        v,
                    );
                }
            }
            object if token(i + 1) == "." && token(i + 3) == "(" => {
                let method = token(i + 2);
                match (object, method, string(i + 4)) {
                    ("go", _, _) => add("goCalls", method),
                    ("msg", "post", Some(target)) if token(i + 5) == "," => {
                        if let Some(msg) = string(i + 6) {
                            add("msgPosts", &format!("{target} -> {msg}"));
                        }
                    }
                    ("factory", "create", Some(target)) => add("factoryCalls", target),
                    ("collectionproxy", "load" | "create" | "unload", Some(target)) => {
                        add("collectionProxyCalls", &format!("{method} -> {target}"))
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    data
}
fn ext(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
}
fn script(p: &str) -> bool {
    matches!(ext(p), "lua" | "script" | "gui_script" | "render_script")
}
fn resource_file(p: &str) -> bool {
    matches!(
        ext(p),
        "go" | "collection"
            | "gui"
            | "factory"
            | "collectionfactory"
            | "collectionproxy"
            | "sprite"
            | "atlas"
            | "tilesource"
            | "tilemap"
            | "particlefx"
            | "sound"
            | "collisionobject"
            | "material"
            | "render"
            | "font"
            | "label"
            | "camera"
            | "model"
            | "spine"
            | "spinemodel"
    )
}
impl Project {
    pub fn dependencies(&self, path: &str) -> Result<V> {
        let s = self.read(path)?;
        let target = self
            .resolve(path)?
            .strip_prefix(&self.root)?
            .to_string_lossy()
            .replace('\\', "/");
        let direct = if script(path) {
            let data = lua(&s);
            let mut paths = vec![];
            for k in ["factoryCalls", "resourceReferences", "requires"] {
                for item in data[k].as_array().unwrap() {
                    let name = item.as_str().unwrap();
                    let value = if k == "requires" {
                        format!("{}.lua", name.replace('.', "/"))
                    } else {
                        name.into()
                    };
                    if !paths.contains(&value) {
                        paths.push(value);
                    }
                }
            }
            paths
        } else if resource_file(path) {
            Field::parse(&s)?.references()
        } else {
            vec![]
        };
        let module = target.strip_suffix(".lua").map(|s| s.replace('/', "."));
        let mut reverse = vec![];
        for p in self.paths()? {
            if !(script(&p) || resource_file(&p)) || p == target {
                continue;
            }
            if let Ok(s) = self.read(&p)
                && (s.contains(&target)
                    || module.as_ref().is_some_and(|name| {
                        script(&p)
                            && s.contains(name)
                            && lua(&s)["requires"]
                                .as_array()
                                .unwrap()
                                .contains(&json!(name))
                    }))
            {
                reverse.push(p);
            }
        }
        Ok(success(json!({"direct":direct,"reverse":reverse})))
    }
    // Validation never asks for reverse edges. Each resource is parsed once, not once per dependency.
    fn missing(&self, root: &Field) -> impl Iterator<Item = String> {
        root.references().into_iter().filter(|dep| {
            !dep.starts_with("builtins/") && !self.resolve(dep).is_ok_and(|p| p.is_file())
        })
    }
    pub fn validate(&self, path: Option<String>) -> Result<V> {
        let files = match path {
            Some(p) => vec![p],
            None => self
                .paths()?
                .into_iter()
                .filter(|p| script(p) || resource_file(p))
                .collect(),
        };
        let mut diagnostics = vec![];
        for file in files {
            let result = self.read(&file).and_then(|s| {
                if resource_file(&file) {
                    for path in self.missing(&Field::parse(&s)?) {
                        diagnostics.push(json!({
                            "file": file, "severity": "warning",
                            "message": format!("Missing dependency: {path}")
                        }));
                    }
                } else if script(&file) {
                    let result = full_moon::parse_fallible(&s, LuaVersion::luajit());
                    for mut d in syntax(result.errors()) {
                        d["file"] = json!(file);
                        diagnostics.push(d);
                    }
                }
                Ok(())
            });
            if let Err(e) = result {
                diagnostics.push(json!({"file":file,"severity":"error","message":e.to_string()}));
            }
        }
        Ok(success(json!({"diagnostics":diagnostics})))
    }
    pub fn context(&self, analyze: bool) -> Result<V> {
        let info = self.info()?;
        let mut data = json!({
            "projectPath": self.root, "inputBindings": self.bindings()?,
            "dependencies": info["dependencies"], "defoldAvailable": self.editor.is_some(),
            "collections": [], "scripts": [], "gameObjects": [], "guis": [], "assets": []
        });
        for (key, from) in [
            ("projectName", "name"),
            ("version", "version"),
            ("bootstrapCollection", "bootstrapCollection"),
        ] {
            if !info[from].is_null() {
                data[key] = info[from].clone();
            }
        }
        let mut duplicates = json!({});
        let mut missing = vec![];
        for file in info["files"].as_array().unwrap() {
            let path = file.as_str().unwrap();
            let key = match ext(path) {
                "collection" => Some("collections"),
                "script" | "gui_script" => Some("scripts"),
                "go" => Some("gameObjects"),
                "gui" => Some("guis"),
                _ => None,
            };
            if let Some(key) = key {
                data[key].as_array_mut().unwrap().push(file.clone());
            }
            if !matches!(ext(path), "project" | "collection")
                && data["assets"].as_array().unwrap().len() < 200
            {
                data["assets"].as_array_mut().unwrap().push(file.clone());
            }
            if !analyze || !resource_file(path) {
                continue;
            }
            let root = Field::parse(&self.read(path)?)?;
            missing.extend(
                self.missing(&root)
                    .map(|dep| json!({"file":path,"resource":dep})),
            );
            if ext(path) == "collection" {
                let mut seen = HashSet::new();
                let mut dup = vec![];
                for id in root.object_ids() {
                    if !seen.insert(id) && !dup.contains(&id) {
                        dup.push(id);
                    }
                }
                if !dup.is_empty() {
                    duplicates[path] = json!(dup);
                }
            }
        }
        if analyze {
            data["duplicateIds"] = duplicates;
            data["missingResources"] = json!(missing);
        }
        Ok(success(data))
    }
}
