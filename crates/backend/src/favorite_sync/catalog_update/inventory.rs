//! Enumeration evidence retained only with the existing bounded retry owner.
use crate::db::CatalogLibraryInventory;
use std::{collections::HashSet, sync::Arc};

#[derive(Clone, Default)]
pub(crate) enum RetainedInventory {
    #[default]
    None,
    Library(Arc<CatalogLibraryInventory>),
    External(Arc<HashSet<String>>),
    /// Membership has already committed; a subsequent detail retry needs no list.
    Reconciled,
}
