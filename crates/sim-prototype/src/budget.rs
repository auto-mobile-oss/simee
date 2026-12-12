//! Node and image budgets per stack screen and for the whole spec.
//!
//! Renderers draw only a stack's top screen, so each screen is charged its own subtree plus
//! everything drawn with it: the content outside the stack and, for a screen holding a nested
//! stack, that stack's largest screen. Sibling screens never count against each other. Every node
//! and image also counts against the whole-spec ceiling.

use crate::contract::Limits;

/// Which bound a charge crossed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    Nodes,
    Images,
    SpecNodes,
    SpecImages,
}

impl Overflow {
    /// The validation message for the overflow.
    pub fn message(self) -> &'static str {
        match self {
            Overflow::Nodes => "Node limit exceeded",
            Overflow::Images => "Image limit exceeded",
            Overflow::SpecNodes => "Spec node limit exceeded",
            Overflow::SpecImages => "Spec image limit exceeded",
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Counts {
    nodes: usize,
    images: usize,
}

impl Counts {
    fn plus(self, other: Counts) -> Counts {
        Counts { nodes: self.nodes + other.nodes, images: self.images + other.images }
    }
}

#[derive(Default)]
struct Scope {
    base: Counts,
    own: Counts,
    children: Counts,
}

pub struct ScreenBudget {
    scopes: Vec<Scope>,
    stacks: Vec<Counts>,
    total: Counts,
    max_nodes: usize,
    max_images: usize,
    max_spec_nodes: usize,
    max_spec_images: usize,
}

impl ScreenBudget {
    pub fn new(limits: &Limits) -> Self {
        ScreenBudget {
            scopes: vec![Scope::default()],
            stacks: Vec::new(),
            total: Counts::default(),
            max_nodes: limits.count("MAX_PROTOTYPE_NODES"),
            max_images: limits.count("MAX_PROTOTYPE_IMAGES"),
            max_spec_nodes: limits.count("MAX_PROTOTYPE_SPEC_NODES"),
            max_spec_images: limits.count("MAX_PROTOTYPE_SPEC_IMAGES"),
        }
    }

    pub fn enter_stack(&mut self) {
        self.stacks.push(Counts::default());
    }

    pub fn enter_screen(&mut self) {
        let parent = self.current();
        let base = parent.base.plus(parent.own).plus(parent.children);
        self.scopes.push(Scope { base, ..Scope::default() });
    }

    pub fn exit_screen(&mut self) {
        let Some(screen) = self.scopes.pop() else { return };
        let extent = screen.own.plus(screen.children);
        if let Some(stack) = self.stacks.last_mut() {
            stack.nodes = stack.nodes.max(extent.nodes);
            stack.images = stack.images.max(extent.images);
        }
    }

    pub fn exit_stack(&mut self) {
        let closed = self.stacks.pop().unwrap_or_default();
        let parent = self.current();
        parent.children = parent.children.plus(closed);
    }

    /// Charges nodes and images to the open screen; returns the first bound crossed.
    pub fn charge(&mut self, nodes: usize, images: usize) -> Option<Overflow> {
        let scope = self.current();
        scope.own.nodes += nodes;
        scope.own.images += images;
        let drawn = scope.base.plus(scope.own).plus(scope.children);
        self.total.nodes += nodes;
        self.total.images += images;
        if drawn.nodes > self.max_nodes {
            Some(Overflow::Nodes)
        } else if self.total.nodes > self.max_spec_nodes {
            Some(Overflow::SpecNodes)
        } else if drawn.images > self.max_images {
            Some(Overflow::Images)
        } else if self.total.images > self.max_spec_images {
            Some(Overflow::SpecImages)
        } else {
            None
        }
    }

    fn current(&mut self) -> &mut Scope {
        if self.scopes.is_empty() {
            self.scopes.push(Scope::default());
        }
        let last = self.scopes.len() - 1;
        &mut self.scopes[last]
    }
}
