// SPDX-License-Identifier: AGPL-3.0-only
//! Files that a test can watch, break or change at the moment before each access.
use crate::{
    file::folder::Folder,
    journals::{Copying, Editing, Edition, Journals, SessionStore},
};
use psys_outlets::{
    BoxFuture,
    store::{Library, StoreError},
};
use psys_types::{Json, Owner, SessionKey};
use std::{io, path::Path, sync::Arc};

pub(super) enum Step<'a> {
    List,
    First(&'a SessionKey),
    Lines(&'a SessionKey),
    Edit,
}

type Before = dyn Fn(Step) -> Result<(), StoreError> + Send + Sync;

pub(super) struct Probe {
    files: Folder,
    before: Box<Before>,
}

impl Probe {
    pub fn new(
        root: &Path,
        before: impl Fn(Step) -> Result<(), StoreError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            files: Folder::new(root.to_owned()),
            before: Box::new(before),
        })
    }
}

impl Journals for Probe {
    fn list(&self, owner: &Owner) -> Result<Vec<(String, Option<Edition>)>, StoreError> {
        (self.before)(Step::List)?;
        self.files.list(owner)
    }
    fn lines(&self, key: &SessionKey) -> Result<Vec<Json>, StoreError> {
        (self.before)(Step::Lines(key))?;
        self.files.lines(key)
    }
    fn first(&self, key: &SessionKey) -> Result<Option<Json>, StoreError> {
        (self.before)(Step::First(key))?;
        self.files.first(key)
    }
    fn title(&self, key: &SessionKey) -> Result<Option<String>, StoreError> {
        self.files.title(key)
    }
    fn set_title(&self, key: &SessionKey, title: &str) -> io::Result<()> {
        self.files.set_title(key, title)
    }
    fn create(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore> {
        self.files.create(key, library)
    }
    fn resume(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore> {
        self.files.resume(key, library)
    }
    fn held(&self, key: &SessionKey) -> io::Result<bool> {
        self.files.held(key)
    }
    fn fork<'a>(
        &'a self,
        from: &'a SessionKey,
        to: &'a SessionKey,
        copy: Copying,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.files.fork(from, to, copy)
    }
    fn edit(&self, key: &SessionKey, change: Editing) -> Result<usize, StoreError> {
        (self.before)(Step::Edit)?;
        self.files.edit(key, change)
    }
}
