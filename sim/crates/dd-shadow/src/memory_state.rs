//! Canonical typed memory state with persistent copy-on-write object blocks.
//! Clone shares unchanged blocks even after execution. No DSON codec or IO.
//! Writer metadata is retained as inert export provenance.
use crate::native_schema::Value;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Debug, Clone)]
pub struct Node(Arc<NodeData>);

#[derive(Debug, Clone)]
pub struct NodeData {
    pub name: String,
    pub body: Body,
    pub(crate) validated: std::sync::OnceLock<(usize, usize)>,
    pub(crate) source_info: u32,
    pub(crate) source_padding: Vec<u8>,
}
#[derive(Debug, Clone)]
pub enum Body {
    Object(Arc<Vec<Node>>),
    Primitive(Value),
}
impl std::ops::Deref for Node {
    type Target = NodeData;
    fn deref(&self) -> &NodeData {
        &self.0
    }
}
impl std::ops::DerefMut for Node {
    fn deref_mut(&mut self) -> &mut NodeData {
        let data = Arc::make_mut(&mut self.0);
        data.validated.take();
        data
    }
}
impl Node {
    pub(crate) fn same_values(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || self.name == other.name && match (&self.body, &other.body) {
                (Body::Primitive(left), Body::Primitive(right)) => left == right,
                (Body::Object(left), Body::Object(right)) => Arc::ptr_eq(left, right)
                    || left.len() == right.len() && left.iter().zip(right.iter())
                        .all(|(a, b)| a.same_values(b)),
                _ => false,
            }
    }

    pub(crate) fn from_data(data: NodeData) -> Self {
        Self(Arc::new(data))
    }
    pub fn primitive(name: &str, value: Value) -> Self {
        Self::from_data(NodeData {
            name: name.into(),
            body: Body::Primitive(value),
            validated: Default::default(),
            source_info: 0,
            source_padding: vec![],
        })
    }
    pub fn object(name: &str, children: Vec<Node>) -> Self {
        Self::from_data(NodeData {
            name: name.into(),
            body: Body::Object(Arc::new(children)),
            validated: Default::default(),
            source_info: 0,
            source_padding: vec![],
        })
    }
    pub fn children(&self) -> Result<&[Node], String> {
        match &self.body {
            Body::Object(v) => Ok(v),
            _ => Err("无法预测: native node is not an object".into()),
        }
    }
    pub fn children_mut(&mut self) -> Result<&mut Vec<Node>, String> {
        match &mut self.body {
            Body::Object(v) => Ok(Arc::make_mut(v)),
            _ => Err("无法预测: native node is not an object".into()),
        }
    }
    pub fn value(&self) -> Result<&Value, String> {
        match &self.body {
            Body::Primitive(v) => Ok(v),
            _ => Err("无法预测: native node is not a primitive".into()),
        }
    }
    pub fn at(&self, path: &str) -> Result<&Node, String> {
        let mut node = self;
        for name in path.trim_matches('/').split('/').filter(|s| !s.is_empty()) {
            node = node
                .children()?
                .iter()
                .find(|n| n.name == name)
                .ok_or_else(|| format!("无法预测: missing native tree path {path}"))?;
        }
        Ok(node)
    }
    pub fn at_mut(&mut self, path: &str) -> Result<&mut Node, String> {
        let mut node = self;
        for name in path.trim_matches('/').split('/').filter(|s| !s.is_empty()) {
            node = node
                .children_mut()?
                .iter_mut()
                .find(|n| n.name == name)
                .ok_or_else(|| format!("无法预测: missing native tree path {path}"))?;
        }
        Ok(node)
    }
    pub fn set(&mut self, value: Value) -> Result<(), String> {
        if self.value()?.kind() != value.kind() {
            return Err("无法预测: native primitive type change".into());
        }
        self.body = Body::Primitive(value);
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct Document {
    pub(crate) root: Arc<Node>,
    nodes: usize,
}
impl Document {
    pub(crate) fn new(root: Node) -> Self {
        let nodes = root.node_count();
        Self {
            root: Arc::new(root),
            nodes,
        }
    }
    pub fn replace(&mut self, path: &str, node: Node) -> Result<(), String> {
        let count = node.validate(path.trim_matches('/').split('/').count() - 1)?;
        let total = self.replacement_size(
            path,
            &node,
            count,
            "无法预测: replacement native node name differs",
        )?;
        self.install_replacement(path, node, total);
        Ok(())
    }
    pub(crate) fn replacement_size(
        &self,
        path: &str,
        node: &Node,
        count: usize,
        name_error: &str,
    ) -> Result<usize, String> {
        let old = self.at(path)?;
        if old.name != node.name {
            return Err(name_error.into());
        }
        let total = self.nodes - old.node_count() + count;
        if total > 100000 {
            return Err("无法预测: invalid native output node count".into());
        }
        Ok(total)
    }
    pub(crate) fn install_replacement(&mut self, path: &str, node: Node, total: usize) {
        *self.at_mut(path).expect("prevalidated replacement path") = node;
        self.nodes = total;
    }
    fn relative<'a>(&self, path: &'a str) -> Result<&'a str, String> {
        let relative = path
            .strip_prefix('/')
            .and_then(|s| s.strip_prefix(self.root.name.as_str()))
            .ok_or("无法预测: memory state root differs")?;
        if !relative.is_empty() && !relative.starts_with('/') {
            return Err("无法预测: memory state root prefix differs".into());
        }
        Ok(relative)
    }
    pub fn at(&self, path: &str) -> Result<&Node, String> {
        self.root.at(self.relative(path)?)
    }
    pub fn at_mut(&mut self, path: &str) -> Result<&mut Node, String> {
        let relative = self.relative(path)?;
        Arc::make_mut(&mut self.root).at_mut(relative)
    }
}
impl Node {
    fn node_count(&self) -> usize {
        if let Some(&(count, _)) = self.validated.get() {
            return count;
        }
        1 + match &self.body {
            Body::Object(c) => c.iter().map(Node::node_count).sum(),
            _ => 0,
        }
    }
    pub(crate) fn validate(&self, depth: usize) -> Result<usize, String> {
        Ok(self.validated_size(depth)?.0)
    }
    // Forks repeatedly reattach the same Buffs. A successful check travels with
    // its immutable node. A deeper insertion must still satisfy the depth bound.
    fn validated_size(&self, depth: usize) -> Result<(usize, usize), String> {
        if let Some(&(count, height)) = self.validated.get()
            && depth + height <= 128
        {
            return Ok((count, height));
        }
        if depth > 128
            || self.name.is_empty()
            || self.name.len() >= 511
            || self.name.contains(['\0', '/'])
        {
            return Err("无法预测: invalid native output node".into());
        }
        let mut count = 1;
        let mut height = 0;
        match &self.body {
            Body::Object(children) => {
                let mut names = BTreeSet::new();
                for child in children.iter() {
                    if !names.insert(&child.name) {
                        return Err("无法预测: duplicate native output child".into());
                    }
                    let (size, child_height) = child.validated_size(depth + 1)?;
                    count += size;
                    height = height.max(child_height + 1);
                }
            }
            Body::Primitive(Value::Float32 { bits, value }) => {
                let f = f32::from_bits(*bits);
                if !f.is_finite() || f64::from(f).to_bits() != value.to_bits() {
                    return Err("无法预测: inconsistent native output float".into());
                }
            }
            Body::Primitive(Value::Strings { values, padding })
                if values.len() != padding.len() =>
            {
                return Err("invalid native string vector padding".into());
            }
            _ => {}
        }
        if count > 100000 {
            return Err("无法预测: invalid native output node count".into());
        }
        let _ = self.validated.set((count, height));
        Ok((count, height))
    }
}
