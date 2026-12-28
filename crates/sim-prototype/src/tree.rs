//! A spec with its node tree walked once. The capability table asks some hundred gates about one spec, and
//! most look at every node: they share the walk, the bindable fields and the platform uses found in it.

use crate::platform_gates::Use;
use serde_json::{Map, Value};
use std::cell::OnceCell;
use std::ops::Deref;

/// Reads as the spec itself; each list is worked out when a gate first asks for it.
pub struct Tree<'a> {
    spec: &'a Value,
    nodes: OnceCell<Vec<(&'a Map<String, Value>, String)>>,
    fields: OnceCell<Vec<(String, &'static str)>>,
    uses: OnceCell<Vec<Use>>,
}

impl<'a> Tree<'a> {
    pub fn new(spec: &'a Value) -> Self {
        Self { spec, nodes: OnceCell::new(), fields: OnceCell::new(), uses: OnceCell::new() }
    }

    /// Every node with its path, in tree order (`walk_nodes`).
    pub(crate) fn nodes(&self) -> &[(&'a Map<String, Value>, String)] {
        self.nodes.get_or_init(|| crate::semantic::walk_nodes(self.spec))
    }

    /// `prototypeFieldsOfKind`: the authored paths of every bindable field of `kind`.
    pub(crate) fn fields_of_kind(&self, kind: &str) -> Vec<String> {
        let fields = self.fields.get_or_init(|| {
            let mut fields = Vec::new();
            let mut visit = |_: &Value, path: &str, kind| fields.push((path.to_owned(), kind));
            for (node, path) in self.nodes() {
                crate::fields::node_fields(node, path, false, &mut visit);
            }
            crate::fields::handler_fields(self.spec, &mut visit);
            fields
        });
        fields.iter().filter(|(_, k)| *k == kind).map(|(path, _)| path.clone()).collect()
    }

    /// What the spec uses of the platform vocabulary.
    pub(crate) fn uses(&self) -> &[Use] {
        self.uses.get_or_init(|| crate::platform_gates::uses(self))
    }
}

impl Deref for Tree<'_> {
    type Target = Value;

    fn deref(&self) -> &Value {
        self.spec
    }
}
