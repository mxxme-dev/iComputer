//! Bounded guest libxml2 tree bridge for local XML documents. All pointers
//! are Darwin LP64 guest allocations; no host libxml pointer or network I/O.
use super::{AppContainer, FrameworkState};
use std::{
    collections::HashMap,
    io::Read,
    sync::{Arc, Mutex},
};
use wineglass_runtime::{
    stubs::{stub_handler, StubArgs, StubHandler, StubOutcome, StubRegistry},
    GuestMemory,
};
use xml::reader::{EventReader, XmlEvent};

const MAX_XML: usize = 2 * 1024 * 1024;
const MAX_NODES: usize = 8192;
const MAX_DEPTH: usize = 64;
const ELEMENT: u32 = 1;
const ATTRIBUTE: u32 = 2;
const TEXT: u32 = 3;
const DOCUMENT: u32 = 9;

#[derive(Clone)]
struct Node {
    kind: u32,
    name: String,
    name_ptr: u64,
    content: String,
    content_ptr: u64,
    parent: u64,
    doc: u64,
    children: Vec<u64>,
    attrs: Vec<u64>,
    version_ptr: u64,
}
struct Tree {
    nodes: HashMap<u64, Node>,
    contexts: HashMap<u64, u64>,
    results: HashMap<u64, (u64, u64)>,
    malloc: StubHandler,
    free: StubHandler,
}
impl Tree {
    fn alloc(&self, a: &StubArgs, m: &mut GuestMemory, size: usize) -> Option<u64> {
        let mut call = a.clone();
        call.args[0] = size as u64;
        let StubOutcome::Return(p) = (self.malloc.lock().unwrap())(&call, m, &mut Vec::new())
        else {
            return None;
        };
        if p == 0 {
            return None;
        }
        if m.write_bytes(p, &vec![0; size]).is_err() {
            self.release(a, m, p);
            return None;
        }
        Some(p)
    }
    fn release(&self, a: &StubArgs, m: &mut GuestMemory, p: u64) {
        if p == 0 {
            return;
        }
        let mut call = a.clone();
        call.args[0] = p;
        let _ = (self.free.lock().unwrap())(&call, m, &mut Vec::new());
    }
    fn string(&self, a: &StubArgs, m: &mut GuestMemory, s: &str) -> Option<u64> {
        if s.len() > MAX_XML || s.contains('\0') {
            return None;
        }
        let p = self.alloc(a, m, s.len() + 1)?;
        if m.write_bytes(p, s.as_bytes()).is_err() {
            self.release(a, m, p);
            return None;
        }
        Some(p)
    }
    fn create(
        &mut self,
        a: &StubArgs,
        m: &mut GuestMemory,
        kind: u32,
        name: &str,
        content: &str,
    ) -> Option<u64> {
        if self.nodes.len() >= MAX_NODES || name.len() > 4096 || content.len() > MAX_XML {
            return None;
        }
        let size = if kind == DOCUMENT { 176 } else { 120 };
        let p = self.alloc(a, m, size)?;
        let name_ptr = if kind == DOCUMENT {
            0
        } else {
            match self.string(a, m, name) {
                Some(n) => n,
                None => {
                    self.release(a, m, p);
                    return None;
                }
            }
        };
        let content_ptr = if kind == TEXT {
            match self.string(a, m, content) {
                Some(n) => n,
                None => {
                    self.release(a, m, name_ptr);
                    self.release(a, m, p);
                    return None;
                }
            }
        } else {
            0
        };
        let version_ptr = if kind == DOCUMENT {
            match self.string(a, m, if content.is_empty() { "1.0" } else { content }) {
                Some(n) => n,
                None => {
                    self.release(a, m, p);
                    return None;
                }
            }
        } else {
            0
        };
        self.nodes.insert(
            p,
            Node {
                kind,
                name: name.into(),
                name_ptr,
                content: content.into(),
                content_ptr,
                parent: 0,
                doc: if kind == DOCUMENT { p } else { 0 },
                children: vec![],
                attrs: vec![],
                version_ptr,
            },
        );
        self.sync(m, p)?;
        Some(p)
    }
    fn sync(&self, m: &mut GuestMemory, p: u64) -> Option<()> {
        let n = self.nodes.get(&p)?;
        let (prev, next) = self
            .nodes
            .get(&n.parent)
            .and_then(|parent| {
                let v = if n.kind == ATTRIBUTE {
                    &parent.attrs
                } else {
                    &parent.children
                };
                let i = v.iter().position(|v| *v == p)?;
                Some((
                    i.checked_sub(1).map(|i| v[i]).unwrap_or(0),
                    v.get(i + 1).copied().unwrap_or(0),
                ))
            })
            .unwrap_or((0, 0));
        m.write_u32(p + 8, n.kind).ok()?;
        for (off, val) in [
            (16, n.name_ptr),
            (24, n.children.first().copied().unwrap_or(0)),
            (32, n.children.last().copied().unwrap_or(0)),
            (40, n.parent),
            (48, next),
            (56, prev),
            (64, n.doc),
        ] {
            m.write_u64(p + off, val).ok()?
        }
        if n.kind == DOCUMENT {
            m.write_u32(p + 76, u32::MAX).ok()?;
            m.write_u64(p + 104, n.version_ptr).ok()?;
            m.write_u32(p + 144, 1).ok()?;
        } else if n.kind != ATTRIBUTE {
            m.write_u64(p + 80, n.content_ptr).ok()?;
            m.write_u64(p + 88, n.attrs.first().copied().unwrap_or(0))
                .ok()?;
        }
        Some(())
    }
    fn refresh(&self, m: &mut GuestMemory, p: u64) -> Option<()> {
        let n = self.nodes.get(&p)?;
        self.sync(m, p)?;
        for &c in n.children.iter().chain(n.attrs.iter()) {
            self.sync(m, c)?
        }
        Some(())
    }
    fn set_doc(&mut self, m: &mut GuestMemory, p: u64, doc: u64, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let n = self.nodes.get_mut(&p)?;
        n.doc = doc;
        let descendants = n
            .children
            .iter()
            .chain(n.attrs.iter())
            .copied()
            .collect::<Vec<_>>();
        self.sync(m, p)?;
        for c in descendants {
            self.set_doc(m, c, doc, depth + 1)?;
        }
        Some(())
    }
    fn detach(&mut self, m: &mut GuestMemory, p: u64) -> Option<()> {
        let par = self.nodes.get(&p)?.parent;
        if let Some(parent) = self.nodes.get_mut(&par) {
            parent.children.retain(|c| *c != p);
            parent.attrs.retain(|c| *c != p);
            self.refresh(m, par)?;
        }
        self.nodes.get_mut(&p)?.parent = 0;
        self.sync(m, p)
    }
    fn add(&mut self, m: &mut GuestMemory, parent: u64, child: u64) -> Option<u64> {
        let parent_node = self.nodes.get(&parent)?;
        let kind = self.nodes.get(&child)?.kind;
        if !matches!(parent_node.kind, DOCUMENT | ELEMENT | ATTRIBUTE)
            || kind == DOCUMENT
            || (kind == ATTRIBUTE && parent_node.kind != ELEMENT)
        {
            return None;
        }
        let mut p = parent;
        let mut depth = 0;
        while p != 0 {
            if p == child || depth >= MAX_DEPTH {
                return None;
            }
            p = self.nodes.get(&p)?.parent;
            depth += 1;
        }
        let doc = parent_node.doc;
        self.detach(m, child)?;
        let n = self.nodes.get_mut(&parent)?;
        if kind == ATTRIBUTE {
            n.attrs.push(child)
        } else {
            n.children.push(child)
        }
        self.nodes.get_mut(&child)?.parent = parent;
        self.set_doc(m, child, doc, depth)?;
        self.refresh(m, parent)?;
        Some(child)
    }
    fn root(&self, p: u64) -> Option<u64> {
        self.nodes
            .get(&p)?
            .children
            .iter()
            .copied()
            .find(|c| self.nodes.get(c).is_some_and(|n| n.kind == ELEMENT))
    }
    fn destroy(&mut self, a: &StubArgs, m: &mut GuestMemory, p: u64) {
        if let Some(n) = self.nodes.remove(&p) {
            for child in n.children.into_iter().chain(n.attrs) {
                self.destroy(a, m, child)
            }
            for ptr in [n.name_ptr, n.content_ptr, n.version_ptr, p] {
                self.release(a, m, ptr)
            }
        }
    }
    fn get_content(&self, p: u64, out: &mut String, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let n = self.nodes.get(&p)?;
        if n.kind == TEXT {
            if out.len() + n.content.len() > MAX_XML {
                return None;
            }
            out.push_str(&n.content)
        } else {
            for c in &n.children {
                self.get_content(*c, out, depth + 1)?
            }
        }
        Some(())
    }
    fn set_content(
        &mut self,
        a: &StubArgs,
        m: &mut GuestMemory,
        p: u64,
        content: &str,
    ) -> Option<()> {
        let kind = self.nodes.get(&p)?.kind;
        if kind == TEXT {
            let new = self.string(a, m, content)?;
            let n = self.nodes.get_mut(&p)?;
            let old = n.content_ptr;
            n.content_ptr = new;
            n.content = content.to_string();
            self.release(a, m, old);
            self.sync(m, p)?;
        } else if kind == ELEMENT || kind == ATTRIBUTE {
            let old = std::mem::take(&mut self.nodes.get_mut(&p)?.children);
            for c in old {
                self.destroy(a, m, c)
            }
            if !content.is_empty() {
                let t = self.create(a, m, TEXT, "text", content)?;
                self.add(m, p, t)?;
            }
            self.refresh(m, p)?;
        } else {
            return None;
        }
        Some(())
    }
    fn parse(&mut self, a: &StubArgs, m: &mut GuestMemory, bytes: &[u8]) -> Option<u64> {
        if bytes.len() > MAX_XML || bytes.windows(9).any(|x| x == b"<!DOCTYPE") {
            return None;
        }
        let doc = self.create(a, m, DOCUMENT, "", "1.0")?;
        let parsed = (|| {
            let mut stack = vec![doc];
            for event in EventReader::new(bytes) {
                match event.ok()? {
                    XmlEvent::StartElement {
                        name, attributes, ..
                    } => {
                        if stack.len() > MAX_DEPTH
                            || name.prefix.is_some()
                            || name.namespace.is_some()
                        {
                            return None;
                        }
                        let n = self.create(a, m, ELEMENT, &name.local_name, "")?;
                        self.add(m, *stack.last()?, n)?;
                        for attr in attributes {
                            if attr.name.prefix.is_some() || attr.name.namespace.is_some() {
                                return None;
                            }
                            let p = self.create(a, m, ATTRIBUTE, &attr.name.local_name, "")?;
                            self.add(m, n, p)?;
                            self.set_content(a, m, p, &attr.value)?;
                        }
                        stack.push(n);
                    }
                    XmlEvent::EndElement { .. } => {
                        if stack.len() <= 1 {
                            return None;
                        }
                        stack.pop();
                    }
                    XmlEvent::Characters(s) | XmlEvent::CData(s) | XmlEvent::Whitespace(s) => {
                        if stack.len() > 1 && !s.is_empty() {
                            let n = self.create(a, m, TEXT, "text", &s)?;
                            self.add(m, *stack.last()?, n)?;
                        }
                    }
                    _ => {}
                }
            }
            if stack.len() != 1 || self.root(doc).is_none() {
                return None;
            }
            Some(doc)
        })();
        if parsed.is_none() {
            self.destroy(a, m, doc)
        }
        parsed
    }
    fn serialize(&self, p: u64, out: &mut String, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH || out.len() > MAX_XML {
            return None;
        }
        let n = self.nodes.get(&p)?;
        match n.kind {
            DOCUMENT => {
                out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
                for c in &n.children {
                    self.serialize(*c, out, depth + 1)?
                }
            }
            TEXT => escape(&n.content, out, false),
            ELEMENT => {
                if !valid_name(&n.name) {
                    return None;
                }
                out.push('<');
                out.push_str(&n.name);
                for attr in &n.attrs {
                    let a = self.nodes.get(attr)?;
                    if !valid_name(&a.name) {
                        return None;
                    }
                    out.push(' ');
                    out.push_str(&a.name);
                    out.push_str("=\"");
                    let mut val = String::new();
                    self.get_content(*attr, &mut val, 0)?;
                    escape(&val, out, true);
                    out.push('"');
                }
                if n.children.is_empty() {
                    out.push_str("/>")
                } else {
                    out.push('>');
                    for c in &n.children {
                        self.serialize(*c, out, depth + 1)?
                    }
                    out.push_str("</");
                    out.push_str(&n.name);
                    out.push('>');
                }
            }
            _ => return None,
        }
        if out.len() > MAX_XML {
            return None;
        }
        Some(())
    }
    fn descendant(&self, p: u64, out: &mut Vec<u64>, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let n = self.nodes.get(&p)?;
        for &c in &n.children {
            out.push(c);
            self.descendant(c, out, depth + 1)?;
        }
        Some(())
    }
    fn xpath(&self, doc: u64, expr: &str) -> Option<Vec<u64>> {
        let mut set = vec![doc];
        let mut path = expr;
        let desc = path.starts_with("//");
        if desc {
            path = &path[2..]
        } else {
            path = path.strip_prefix('/').unwrap_or(path);
        }
        if path.is_empty() {
            return Some(set);
        }
        for (i, step) in path.split('/').enumerate() {
            if step.is_empty()
                || !(step == "*"
                    || step == "text()"
                    || valid_name(step)
                    || step.strip_prefix('@').is_some_and(valid_name))
            {
                return None;
            }
            let mut next = Vec::new();
            for p in set {
                let mut candidates = Vec::new();
                let node = self.nodes.get(&p)?;
                if i == 0 && desc {
                    self.descendant(p, &mut candidates, 0)?;
                } else if step.starts_with('@') {
                    candidates.extend(&node.attrs)
                } else {
                    candidates.extend(&node.children)
                }
                for c in candidates {
                    let n = self.nodes.get(&c)?;
                    if (step == "*" && n.kind == ELEMENT)
                        || (step == "text()" && n.kind == TEXT)
                        || (n.kind == ATTRIBUTE && step.strip_prefix('@') == Some(&n.name))
                        || (n.kind == ELEMENT && n.name == step)
                    {
                        next.push(c)
                    }
                }
            }
            set = next;
        }
        Some(set)
    }
    fn xpath_result(&mut self, a: &StubArgs, m: &mut GuestMemory, nodes: Vec<u64>) -> Option<u64> {
        if self.results.len() >= 256 {
            return None;
        }
        let arr = if nodes.is_empty() {
            0
        } else {
            self.alloc(a, m, nodes.len() * 8)?
        };
        let ns = self.alloc(a, m, 16)?;
        let obj = self.alloc(a, m, 72)?;
        for (i, n) in nodes.iter().enumerate() {
            m.write_u64(arr + i as u64 * 8, *n).ok()?
        }
        m.write_u32(ns, nodes.len() as u32).ok()?;
        m.write_u32(ns + 4, nodes.len() as u32).ok()?;
        m.write_u64(ns + 8, arr).ok()?;
        m.write_u32(obj, 1).ok()?;
        m.write_u64(obj + 8, ns).ok()?;
        self.results.insert(obj, (ns, arr));
        Some(obj)
    }
}
fn valid_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|v| v == '_' || v.is_alphabetic())
        && c.all(|v| v == '_' || v == '-' || v == '.' || v.is_alphanumeric())
}
fn escape(s: &str, out: &mut String, attr: bool) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}
fn read_file(c: &AppContainer, path: &str) -> Option<Vec<u8>> {
    if path.starts_with("/home/") {
        let p = c.file(path)?;
        let mut v = Vec::new();
        std::fs::File::open(p)
            .ok()?
            .take((MAX_XML + 1) as u64)
            .read_to_end(&mut v)
            .ok()?;
        return (v.len() <= MAX_XML).then_some(v);
    }
    let k = path
        .strip_prefix("/app/")
        .unwrap_or(path)
        .trim_start_matches("./");
    if k.starts_with('/') || k.contains(['\\', ':', '\0']) || k.split('/').any(|p| p == "..") {
        return None;
    }
    let b = c.files.get(k)?;
    (b.len() <= MAX_XML).then(|| b.as_ref().clone())
}
fn cstr(m: &GuestMemory, p: u64) -> Option<String> {
    if p == 0 {
        return None;
    }
    let s = m.read_cstring(p, MAX_XML + 1).ok()?;
    (s.len() <= MAX_XML).then_some(s)
}
fn run(
    tree: &mut Tree,
    state: &Arc<Mutex<FrameworkState>>,
    name: &str,
    a: &StubArgs,
    m: &mut GuestMemory,
) -> Option<u64> {
    let [x, y, ..] = a.args;
    Some(match name {
        "xmlNewDoc" => tree.create(
            a,
            m,
            DOCUMENT,
            "",
            &cstr(m, x).unwrap_or_else(|| "1.0".into()),
        )?,
        "xmlNewNode" => {
            if x != 0 {
                return None;
            }
            let name = cstr(m, y)?;
            if !valid_name(&name) {
                return None;
            }
            tree.create(a, m, ELEMENT, &name, "")?
        }
        "xmlNewText" => tree.create(a, m, TEXT, "text", &cstr(m, x).unwrap_or_default())?,
        "xmlAddChild" => tree.add(m, x, y)?,
        "xmlDocSetRootElement" => {
            if tree.nodes.get(&x)?.kind != DOCUMENT || tree.nodes.get(&y)?.kind != ELEMENT {
                return None;
            }
            let old = tree.root(x).unwrap_or(0);
            if old == y {
                return Some(0);
            }
            if old != 0 {
                tree.detach(m, old)?;
            }
            tree.add(m, x, y)?;
            old
        }
        "xmlDocGetRootElement" => tree.root(x).unwrap_or(0),
        "xmlFreeDoc" => {
            if tree.nodes.get(&x).is_some_and(|n| n.kind == DOCUMENT) {
                tree.destroy(a, m, x);
            }
            0
        }
        "xmlNodeSetContent" => {
            tree.set_content(a, m, x, &cstr(m, y).unwrap_or_default())?;
            0
        }
        "xmlNodeGetContent" => {
            let mut s = String::new();
            tree.get_content(x, &mut s, 0)?;
            tree.string(a, m, &s)?
        }
        "xmlStrcmp" => {
            let (l, r) = (cstr(m, x), cstr(m, y));
            match l.cmp(&r) {
                std::cmp::Ordering::Less => (-1i32) as u32 as u64,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            }
        }
        "xmlReadMemory" => {
            if y > MAX_XML as u64 {
                return None;
            }
            let b = m.read_bytes(x, y as usize).ok()?;
            tree.parse(a, m, &b)?
        }
        "xmlReadFile" => {
            let path = cstr(m, x)?;
            let b = read_file(state.lock().unwrap().container.as_ref()?, &path)?;
            tree.parse(a, m, &b)?
        }
        "xmlSaveFile" => {
            let path = cstr(m, x)?;
            let mut output = String::new();
            tree.serialize(y, &mut output, 0)?;
            let g = state.lock().unwrap();
            if !super::nsdata_storage::write(g.container.as_ref()?, &path, output.as_bytes(), true)
            {
                return None;
            }
            output.len() as u64
        }
        "xmlXPathNewContext" => {
            if tree.contexts.len() >= 256 || tree.nodes.get(&x)?.kind != DOCUMENT {
                return None;
            }
            let p = tree.alloc(a, m, 512)?;
            m.write_u64(p, x).ok()?;
            tree.contexts.insert(p, x);
            p
        }
        "xmlXPathEvalExpression" => {
            let expr = cstr(m, x)?;
            let doc = *tree.contexts.get(&y)?;
            let nodes = tree.xpath(doc, &expr)?;
            tree.xpath_result(a, m, nodes)?
        }
        "xmlXPathFreeContext" => {
            if tree.contexts.remove(&x).is_some() {
                tree.release(a, m, x)
            }
            0
        }
        "xmlXPathFreeObject" => {
            if let Some((ns, arr)) = tree.results.remove(&x) {
                for p in [arr, ns, x] {
                    tree.release(a, m, p)
                }
            }
            0
        }
        "xmlSetGenericErrorFunc" => 0, // Custom callbacks not invoked; parser returns the documented failure result.
        _ => return None,
    })
}
pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    let (Some(malloc), Some(free)) = (
        reg.registered_handler("malloc"),
        reg.registered_handler("free"),
    ) else {
        return;
    };
    let tree = Arc::new(Mutex::new(Tree {
        nodes: HashMap::new(),
        contexts: HashMap::new(),
        results: HashMap::new(),
        malloc,
        free,
    }));
    for name in [
        "xmlNewDoc",
        "xmlNewNode",
        "xmlNewText",
        "xmlAddChild",
        "xmlDocSetRootElement",
        "xmlDocGetRootElement",
        "xmlFreeDoc",
        "xmlNodeSetContent",
        "xmlNodeGetContent",
        "xmlStrcmp",
        "xmlReadMemory",
        "xmlReadFile",
        "xmlSaveFile",
        "xmlXPathNewContext",
        "xmlXPathEvalExpression",
        "xmlXPathFreeContext",
        "xmlXPathFreeObject",
        "xmlSetGenericErrorFunc",
    ] {
        let tree = tree.clone();
        let state = state.clone();
        reg.register(
            name,
            stub_handler(move |a, m, _| {
                let result = run(&mut tree.lock().unwrap(), &state, name, a, m);
                if std::env::var_os("WINEGLASS_XML_TRACE").is_some() {
                    eprintln!("[xml] {name} -> {result:?}")
                }
                StubOutcome::Return(result.unwrap_or(if name == "xmlSaveFile" {
                    u32::MAX as u64
                } else {
                    0
                }))
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_runtime::stubs::{HEAP_BASE, HEAP_SIZE};
    #[test]
    fn local_document_links_roundtrip_and_xpath() {
        let mut reg = StubRegistry::with_builtins();
        install(&mut reg, Arc::new(Mutex::new(FrameworkState::new())));
        let mut m = GuestMemory::new();
        m.map_region(HEAP_BASE, HEAP_SIZE);
        m.map_region(0x1000, 0x1000);
        let mut call = |name: &str, args: [u64; 8], m: &mut GuestMemory| match reg
            .dispatch(name, args, 0, 0, 0, m)
            .unwrap()
        {
            StubOutcome::Return(v) => v,
            _ => panic!(),
        };
        let xml = b"<root><entry id=\"a\">hello &amp; world</entry><entry>second</entry></root>";
        m.write_bytes(0x1000, xml).unwrap();
        let doc = call(
            "xmlReadMemory",
            [0x1000, xml.len() as u64, 0, 0, 0, 0, 0, 0],
            &mut m,
        );
        assert_ne!(doc, 0);
        let root = call("xmlDocGetRootElement", [doc, 0, 0, 0, 0, 0, 0, 0], &mut m);
        let child = m.read_u64(root + 24).unwrap();
        assert_eq!(m.read_u64(child + 40).unwrap(), root);
        assert_eq!(m.read_u64(child + 64).unwrap(), doc);
        let sibling = m.read_u64(child + 48).unwrap();
        assert_ne!(sibling, 0);
        assert_eq!(m.read_u64(sibling + 56).unwrap(), child);
        let content = call("xmlNodeGetContent", [child, 0, 0, 0, 0, 0, 0, 0], &mut m);
        assert_eq!(m.read_cstring(content, 100).unwrap(), "hello & world");
        m.write_bytes(0x1100, b"/root/entry\0").unwrap();
        let ctx = call("xmlXPathNewContext", [doc, 0, 0, 0, 0, 0, 0, 0], &mut m);
        let result = call(
            "xmlXPathEvalExpression",
            [0x1100, ctx, 0, 0, 0, 0, 0, 0],
            &mut m,
        );
        assert_ne!(result, 0);
        let ns = m.read_u64(result + 8).unwrap();
        assert_eq!(m.read_u32(ns).unwrap(), 2);
        let array = m.read_u64(ns + 8).unwrap();
        assert_eq!(m.read_u64(array).unwrap(), child);
        call("xmlXPathFreeObject", [result, 0, 0, 0, 0, 0, 0, 0], &mut m);
        call("xmlXPathFreeContext", [ctx, 0, 0, 0, 0, 0, 0, 0], &mut m);
        call("xmlFreeDoc", [doc, 0, 0, 0, 0, 0, 0, 0], &mut m);
        assert_eq!(
            call("xmlDocGetRootElement", [doc, 0, 0, 0, 0, 0, 0, 0], &mut m),
            0
        );
    }
}
