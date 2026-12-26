//! Which form of user code a vCPU gets. One page of RAM can be at many virtual addresses, as a library's is in every process that has it, and
//! a block is either for one of them, or *shared*: for all ([`shared_key`]).
//!
//! - A block for the address goes before a shared one: it is linked to other pages, and it needs no look at where it is.
//! - Code gets blocks for its address as long as it is at one alone. A shared one is made where the page's last block for an address was
//!   for another one.
//! - Who has run shared blocks often asks for a block of its own, and gets no shared one then.
//!
//! Both are in the same lists of their page, so a store or an eviction takes either away like any other block.

use emu_x86gen::{Key, shared_key};

use crate::books::pack;
use crate::{Block, Cache, Inside, PageId, Watched};

/// A block that was found for an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Form {
    pub block: Block,
    /// It is for every address.
    pub shared: bool,
}

impl Cache {
    /// The block for `key`: one for its address if there is one, or else, unless `own`, a shared one. Takes no lock.
    pub fn find_form(&self, inside: &Inside<'_>, key: &Key, own: bool) -> Option<Form> {
        let find = |key: &Key, shared| self.find(inside, key).map(|block| Form { block, shared });
        find(key, false).or_else(|| shared_key(key).filter(|_| !own).and_then(|key| find(&key, true)))
    }

    /// [`Cache::watch_for`] where [`Cache::find_form`] found nothing for `key`, and the key of the block to make: a shared one's or, always with
    /// `own`, the same. All in one hold of the lock.
    pub fn watch_form(&self, key: &Key, own: bool, lines: u64) -> (Watched, Option<PageId>, Key) {
        let mut books = self.books();
        let to = shared_key(key).filter(|_| !own && pack(key).is_some_and(|k| books.is_elsewhere(k))).unwrap_or(*key);
        let page = pack(&to).and_then(|k| books.page(k));
        (self.watch_in(&mut books, key.frame, lines), page, to)
    }
}
