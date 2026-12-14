//! Defold text protobufs. Keep byte spans so editing one instance never rewrites its siblings.
use crate::{Project, V, api::*, changed, files, json};
use anyhow::{Context, Result, ensure};
use std::ops::Range;

#[derive(Default)]
pub struct Field {
    name: String,
    value: String,
    children: Vec<Field>,
    span: Range<usize>,
}
struct Parser<'a> {
    src: &'a str,
    at: usize,
}
impl Parser<'_> {
    fn rest(&self) -> &str {
        &self.src[self.at..]
    }
    fn skip(&mut self) {
        loop {
            let rest = self.src[self.at..]
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';'));
            self.at = self.src.len() - rest.len();
            if rest.starts_with('#') || rest.starts_with("//") || rest.starts_with("--") {
                self.at += rest.find('\n').unwrap_or(rest.len());
            } else {
                break;
            }
        }
    }
    fn word(&mut self) -> Result<String> {
        let s = self
            .rest()
            .split(|c: char| c.is_whitespace() || ":{};,\"".contains(c))
            .next()
            .unwrap_or_default();
        ensure!(
            !s.is_empty(),
            "Expected protobuf field/value at byte {}",
            self.at
        );
        let s = s.to_string();
        self.at += s.len();
        Ok(s)
    }
    fn string(&mut self) -> Result<String> {
        let mut v = String::new();
        while self.rest().starts_with('"') {
            let mut escaped = false;
            let end = self
                .rest()
                .bytes()
                .enumerate()
                .skip(1)
                .find_map(|(i, b)| {
                    let close = b == b'"' && !escaped;
                    escaped = b == b'\\' && !escaped;
                    close.then_some(i + 1)
                })
                .context("Unclosed resource string")?;
            let raw = &self.rest()[..end];
            v.push_str(
                &serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw[1..end - 1].into()),
            );
            self.at += end;
            self.skip();
        }
        Ok(v)
    }
    fn fields(&mut self, depth: usize) -> Result<Vec<Field>> {
        ensure!(depth < 100, "Resource nesting too deep");
        let mut fields = vec![];
        loop {
            self.skip();
            if self.rest().is_empty() {
                ensure!(depth == 0, "Unclosed resource block");
                break;
            }
            if self.rest().starts_with('}') {
                ensure!(depth > 0, "Unexpected closing brace");
                self.at += 1;
                break;
            }
            let start = self.at;
            let name = self.word()?;
            self.skip();
            let colon = self.rest().starts_with(':');
            if colon {
                self.at += 1;
                self.skip();
            }
            let mut field = Field {
                name,
                ..Field::default()
            };
            if self.rest().starts_with('{') {
                self.at += 1;
                field.children = self.fields(depth + 1)?;
            } else {
                ensure!(colon, "Expected : after {}", field.name);
                field.value = if self.rest().starts_with('"') {
                    self.string()?
                } else {
                    self.word()?
                };
            }
            field.span = start..self.at;
            fields.push(field);
        }
        Ok(fields)
    }
}
impl Field {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(Self {
            children: Parser { src: s, at: 0 }.fields(0)?,
            ..Self::default()
        })
    }
    fn child(&self, name: &str) -> Option<&Self> {
        self.children.iter().find(|n| n.name == name)
    }
    fn get(&self, name: &str) -> &str {
        self.child(name).map_or("", |n| &n.value)
    }
    fn objects(&self) -> impl Iterator<Item = &Self> {
        self.child("collection")
            .unwrap_or(self)
            .children
            .iter()
            .filter(|n| {
                matches!(
                    n.name.as_str(),
                    "instances" | "embedded_instances" | "game_objects"
                )
            })
    }
    pub fn object_ids(&self) -> impl Iterator<Item = &str> {
        self.objects().map(|o| o.get("id"))
    }
    /// Unique project-relative resource paths, including those in embedded `data` strings.
    pub fn references(&self) -> Vec<String> {
        let mut paths = vec![];
        self.collect_references(&mut paths, 0);
        let mut seen = std::collections::HashSet::new();
        paths.retain(|p| seen.insert(p.clone()));
        paths
    }
    fn collect_references(&self, out: &mut Vec<String>, depth: usize) {
        for child in &self.children {
            let value = child.value.trim_start_matches('/');
            if child.name == "data" && value.contains('{') && depth < 6 {
                if let Ok(n) = Self::parse(value) {
                    n.collect_references(out, depth + 1);
                }
            } else if !value.is_empty()
                && (matches!(
                    child.name.as_str(),
                    "component"
                        | "prototype"
                        | "collection"
                        | "script"
                        | "material"
                        | "font"
                        | "tile_set"
                        | "atlas"
                        | "image"
                        | "sound"
                        | "resource"
                        | "path"
                        | "template"
                        | "particlefx"
                        | "vertex_program"
                        | "fragment_program"
                        | "mesh"
                        | "skeleton"
                        | "animations"
                        | "tilesource"
                        | "collision_shape"
                ) || child.name.ends_with(".resource")
                    || child.name.ends_with(".path")
                    || child.name == "data" && value.contains('.')
                    || child.name == "texture" && value.contains('/'))
                && value.contains('.')
            {
                out.push(value.to_string());
            }
            child.collect_references(out, depth);
        }
    }
    fn object(&self) -> V {
        let embedded = Self::parse(self.get("data")).unwrap_or_default();
        let components: Vec<_> = self
            .children
            .iter()
            .chain(&embedded.children)
            .filter(|c| matches!(c.name.as_str(), "components" | "embedded_components"))
            .map(|c| {
                let mut obj = json!({"type":c.get("type"),"id":c.get("id")});
                if let Some(path) = c.child("component").or_else(|| c.child("data")) {
                    obj["path"] = json!(path.value.trim_start_matches('/'));
                }
                obj
            })
            .collect();
        let mut obj = json!({"id":self.get("id"),"components":components});
        if let Some(p) = self.child("parent") {
            obj["parent"] = json!(p.value);
        }
        for key in ["position", "rotation", "scale", "scale3"] {
            if let Some(v) = self.child(key) {
                let mut vec = json!({});
                for k in ["x", "y", "z", "w"] {
                    if let Ok(n) = v.get(k).parse::<f64>() {
                        vec[k] = json!(n);
                    }
                }
                obj[if key == "scale3" { "scale" } else { key }] = vec;
            }
        }
        obj
    }
}
pub fn collection(path: &str, s: &str) -> Result<V> {
    let root = Field::parse(s)?;
    Ok(json!({"path":path,"gameObjects":root.objects().map(Field::object).collect::<Vec<_>>()}))
}
fn quote(s: &str) -> String {
    json!(s).to_string()
}
fn vector(v: &Vector, default: f64) -> String {
    format!(
        "{{ x: {} y: {} z: {} }}",
        v.x.unwrap_or(default),
        v.y.unwrap_or(default),
        v.z.unwrap_or_default()
    )
}
impl Project {
    pub fn create_collection(&self, a: Collection) -> Result<V> {
        self.save(
            &a.path,
            &format!("name: {}\nscale_along_z: 0\n", quote(&a.name)),
            false,
            true,
        )?;
        Ok(changed(
            json!({"path":a.path}),
            format!("Created collection {}.", a.path),
        ))
    }
    pub fn add_object(&self, a: AddObject) -> Result<V> {
        let mut s = self.read(&a.collection)?;
        let root = Field::parse(&s)?;
        ensure!(
            !a.id.is_empty() && !root.objects().any(|o| o.get("id") == a.id),
            "Empty or duplicate object ID"
        );
        let at = root.child("collection").map_or(s.len(), |n| n.span.end - 1);
        let block = format!(
            "\nembedded_instances {{\n  id: {}\n  data: \"\"\n  position {}\n  rotation {{ x: 0 y: 0 z: 0 w: 1 }}\n  scale3 {{ x: 1 y: 1 z: 1 }}\n}}\n",
            quote(&a.id),
            vector(&a.position, 0.)
        );
        s.insert_str(at, &block);
        self.save(&a.collection, &s, true, false)?;
        Ok(changed(
            json!({"collection":a.collection,"id":a.id}),
            format!("Added game object \"{}\" to {}.", a.id, a.collection),
        ))
    }
    pub fn remove_object(&self, a: RemoveObject) -> Result<V> {
        files::confirm(a.confirm, &a.collection)?;
        let mut s = self.read(&a.collection)?;
        let root = Field::parse(&s)?;
        let mut found = root.objects().filter(|o| o.get("id") == a.id);
        let object = found
            .next()
            .ok_or_else(|| files::error("FILE_NOT_FOUND", &a.collection, "Object not found"))?;
        ensure!(found.next().is_none(), "Ambiguous object ID");
        s.replace_range(object.span.clone(), "");
        self.save(&a.collection, &s, true, false)?;
        Ok(changed(
            json!({"collection":a.collection,"id":a.id}),
            format!("Removed game object \"{}\" from {}.", a.id, a.collection),
        ))
    }
    pub fn create_gui(&self, a: Gui) -> Result<V> {
        let s = format!(
            "script: {}\nmaterial: \"/builtins/materials/gui.material\"\nfonts {{ name: \"system_font\" font: \"/builtins/fonts/default.font\" }}\n",
            quote(&a.script.unwrap_or_default())
        );
        self.save(&a.path, &s, false, true)?;
        Ok(changed(
            json!({"path":a.path}),
            format!("Created GUI {}.", a.path),
        ))
    }
    pub fn gui_node(&self, a: Node) -> Result<V> {
        let mut s = self.read(&a.gui)?;
        let root = Field::parse(&s)?;
        ensure!(
            !a.id.is_empty()
                && !root
                    .children
                    .iter()
                    .any(|n| n.name == "nodes" && n.get("id") == a.id),
            "Empty or duplicate node ID"
        );
        s.push_str(&format!(
            "\nnodes {{\n  id: {}\n  type: TYPE_{}\n  position {}\n  size {}\n  rotation {{ x: 0 y: 0 z: 0 w: 1 }}\n  scale {{ x: 1 y: 1 z: 1 w: 1 }}\n  color {{ x: 1 y: 1 z: 1 w: 1 }}\n",
            quote(&a.id),
            a.r#type.label().to_uppercase(),
            vector(&a.position, 0.),
            vector(&a.size, 100.)
        ));
        if a.r#type == NodeType::Text {
            s.push_str("  font: \"system_font\"\n");
        }
        if let Some(text) = a.text {
            s.push_str(&format!("  text: {}\n", quote(&text)));
        }
        s.push_str("}\n");
        self.save(&a.gui, &s, true, false)?;
        Ok(changed(
            json!({"gui":a.gui,"id":a.id}),
            format!("Added GUI node \"{}\" to {}.", a.id, a.gui),
        ))
    }
    fn binding_path(&self) -> Result<String> {
        let s = self.settings()?;
        let configured = s["input"]["game_binding"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('/');
        if configured.is_empty() || configured.starts_with("builtins/") {
            return Ok("input/game.input_binding".into());
        }
        Ok(configured.strip_suffix('c').unwrap_or(configured).into())
    }
    pub fn bindings(&self) -> Result<Vec<V>> {
        let path = self.binding_path()?;
        if !self.resolve(&path)?.exists() {
            return Ok(vec![]);
        }
        let root = Field::parse(&self.read(&path)?)?;
        Ok(root
            .children
            .iter()
            .filter_map(|n| {
                let kind = n.name.strip_suffix("_trigger")?;
                let action = n.get("action");
                let input = n.get("input");
                (!action.is_empty() && !input.is_empty())
                    .then(|| json!({"action":action,"input":input,"type":kind}))
            })
            .collect())
    }
    pub fn add_binding(&self, a: Binding) -> Result<V> {
        ensure!(
            !a.action.is_empty()
                && !a.input.is_empty()
                && a.input
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            "Invalid binding"
        );
        let path = self.binding_path()?;
        let mut s = if self.resolve(&path)?.exists() {
            self.read(&path)?
        } else {
            String::new()
        };
        s.push_str(&format!(
            "\n{}_trigger {{\n  input: {}\n  action: {}\n}}\n",
            a.r#type.label(),
            a.input,
            quote(&a.action)
        ));
        self.save(&path, &s, true, false)?;
        Ok(changed(
            json!({"action":a.action,"input":a.input}),
            format!("Added input binding {} -> {}.", a.input, a.action),
        ))
    }
}
