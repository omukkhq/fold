use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use fold_core::FoldError;
use fold_core::object::ObjectHash;
use fold_core::tree::FlatTree;

use crate::compare::load_flat;
use crate::lock;
use crate::objects::ObjectStore;

/// The flat trees that the workspaces of one project hold at the moment, by tree hash, so workspaces on the same tree share one list. Only weak references are kept: a list leaves memory with its last user.
#[derive(Debug, Default)]
pub struct SharedTrees(Mutex<HashMap<ObjectHash, Weak<FlatTree>>>);

impl SharedTrees {
    /// The list of the stored tree `tree`, from another holder when there is one. The lock is free while a tree loads, so two first loads of one tree can both read it; the later one then takes the list of the earlier.
    pub fn load(
        &self,
        objects: &ObjectStore,
        tree: &ObjectHash,
    ) -> Result<Arc<FlatTree>, FoldError> {
        if let Some(held) = self.held(tree) {
            return Ok(held);
        }
        let loaded = Arc::new(load_flat(objects, tree)?);
        let mut trees = lock(&self.0);
        if let Some(held) = trees.get(tree).and_then(Weak::upgrade) {
            return Ok(held);
        }
        trees.retain(|_, held| held.strong_count() > 0);
        trees.insert(*tree, Arc::downgrade(&loaded));
        Ok(loaded)
    }

    fn held(&self, tree: &ObjectHash) -> Option<Arc<FlatTree>> {
        lock(&self.0).get(tree).and_then(Weak::upgrade)
    }
}

#[cfg(test)]
mod tests {
    use fold_core::object::ObjectKind;
    use fold_core::tree::{EntryKind, FlatEntry};

    use super::*;
    use crate::revision_store::write_initial_tree;

    fn stored(objects: &ObjectStore, content: &[u8]) -> ObjectHash {
        let hash = objects.write(ObjectKind::Blob, content).unwrap();
        let entry = FlatEntry {
            kind: EntryKind::File,
            hash,
        };
        write_initial_tree(objects, FlatTree::from([(b"a.txt".to_vec(), entry)])).unwrap()
    }

    #[test]
    fn holders_of_one_tree_share_its_list_until_the_last_one_drops_it() {
        let dir = tempfile::tempdir().unwrap();
        let objects = ObjectStore::open(&dir.path().join(".fold")).unwrap();
        let (one, two) = (stored(&objects, b"one"), stored(&objects, b"two"));
        let trees = SharedTrees::default();
        let first = trees.load(&objects, &one).unwrap();
        let second = trees.load(&objects, &one).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let other = trees.load(&objects, &two).unwrap();
        assert_ne!(first, other);

        drop(first);
        assert!(trees.held(&one).is_some(), "the second holder keeps it");
        drop(second);
        assert!(
            trees.held(&one).is_none(),
            "nothing outlives the last holder"
        );
        let three = trees.load(&objects, &stored(&objects, b"three")).unwrap();
        assert_eq!(lock(&trees.0).len(), 2, "a load drops the released entries");
        assert_eq!(
            *trees.load(&objects, &one).unwrap(),
            load_flat(&objects, &one).unwrap()
        );
        drop((other, three));
    }
}
