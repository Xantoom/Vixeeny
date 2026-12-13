// SPDX-License-Identifier: GPL-3.0-or-later
//! Unlimited undo/redo as invertible edits.

use crate::model::{Annotation, AnnotationId, Document, Item};

#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    Add {
        index: usize,
        item: Item,
    },
    Remove {
        index: usize,
        item: Item,
    },
    Replace {
        id: AnnotationId,
        old: Annotation,
        new: Annotation,
    },
    /// Every annotation goes (`items`: all of them, in order).
    Clear {
        items: Vec<Item>,
    },
    /// The inverse of [`Edit::Clear`]: they all come back.
    Restore {
        items: Vec<Item>,
    },
}

impl Edit {
    fn apply_inverse(&self, doc: &mut Document) {
        match self {
            Self::Add { item, .. } => doc.items.retain(|i| i.id != item.id),
            Self::Remove { index, item } => doc.items.insert((*index).min(doc.items.len()), item.clone()),
            Self::Replace { id, old, .. } => {
                if let Some(item) = doc.items.iter_mut().find(|i| i.id == *id) {
                    item.annotation = old.clone();
                }
            }
            Self::Clear { items } => doc.items.clone_from(items),
            Self::Restore { .. } => doc.items.clear(),
        }
    }

    fn apply(&self, doc: &mut Document) {
        match self {
            Self::Add { index, item } => doc.items.insert((*index).min(doc.items.len()), item.clone()),
            Self::Remove { item, .. } => doc.items.retain(|i| i.id != item.id),
            Self::Replace { id, new, .. } => {
                if let Some(i) = doc.items.iter_mut().find(|i| i.id == *id) {
                    i.annotation = new.clone();
                }
            }
            Self::Clear { .. } => doc.items.clear(),
            Self::Restore { items } => doc.items.clone_from(items),
        }
    }
}

#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// Counts the changes made to the document: equal revisions, same annotations.
    revision: u64,
    /// The last edit was a nudge: the next nudge of the same annotation joins it.
    nudging: bool,
}

impl History {
    /// Applies a new edit; the redo branch is dropped. Capped at 200 edits to bound memory in long live sessions.
    pub fn commit(&mut self, doc: &mut Document, edit: Edit) {
        const MAX_UNDO: usize = 200;
        edit.apply(doc);
        self.revision += 1;
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(edit);
        self.redo.clear();
        self.nudging = false;
    }

    /// Moves annotation `id` from `old` to `new` (the arrow keys): presses in a row are one step to undo, one copy of
    /// the annotation, however long a key is held.
    pub(crate) fn nudge(&mut self, doc: &mut Document, id: AnnotationId, old: Annotation, new: Annotation) {
        if self.nudging
            && let Some(Edit::Replace { id: last, new: moved, .. }) = self.undo.last_mut()
            && *last == id
        {
            if let Some(item) = doc.items.iter_mut().find(|i| i.id == id) {
                item.annotation = new.clone();
            }
            *moved = new;
            self.revision += 1;
            return;
        }
        self.commit(doc, Edit::Replace { id, old, new });
        self.nudging = true;
    }

    /// Returns the edit undone, if any.
    pub fn undo(&mut self, doc: &mut Document) -> Option<Edit> {
        self.undo_in_place(doc).then(|| self.redo.last().cloned()).flatten()
    }

    /// The editor needs the document update, not another owned copy of the full edit.
    pub(crate) fn undo_in_place(&mut self, doc: &mut Document) -> bool {
        let Some(edit) = self.undo.pop() else {
            return false;
        };
        edit.apply_inverse(doc);
        self.revision += 1;
        self.redo.push(edit);
        self.nudging = false;
        true
    }

    pub fn redo(&mut self, doc: &mut Document) -> Option<Edit> {
        self.redo_in_place(doc).then(|| self.undo.last().cloned()).flatten()
    }

    pub(crate) fn redo_in_place(&mut self, doc: &mut Document) -> bool {
        let Some(edit) = self.redo.pop() else {
            return false;
        };
        edit.apply(doc);
        self.revision += 1;
        self.undo.push(edit);
        self.nudging = false;
        true
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Point;
    use crate::model::{Color, Style};

    fn line(x: f32) -> Annotation {
        Annotation::Line {
            from: Point::new(0.0, 0.0),
            to: Point::new(x, 0.0),
            style: Style { color: Color::PALETTE[0], width: 1.0 },
        }
    }

    fn add(doc: &mut Document, h: &mut History, a: Annotation) -> AnnotationId {
        let id = doc.fresh_id();
        let index = doc.items.len();
        h.commit(doc, Edit::Add { index, item: Item { id, annotation: a } });
        id
    }

    #[test]
    fn undo_redo_round_trip_for_every_edit() {
        let mut doc = Document::new(100, 100);
        let mut h = History::default();
        let before = doc.clone();
        let a = add(&mut doc, &mut h, line(1.0));
        let b = add(&mut doc, &mut h, line(2.0));
        h.commit(&mut doc, Edit::Replace { id: a, old: line(1.0), new: line(9.0) });
        let item_b = doc.items.iter().find(|i| i.id == b).cloned().unwrap();
        h.commit(&mut doc, Edit::Remove { index: 1, item: item_b });
        let after = doc.clone();
        assert_eq!(doc.items.len(), 1);

        while h.undo(&mut doc).is_some() {}
        assert_eq!(doc.items, before.items);
        while h.redo(&mut doc).is_some() {}
        assert_eq!(doc.items, after.items);
    }

    #[test]
    fn removal_restores_the_original_position() {
        let mut doc = Document::new(10, 10);
        let mut h = History::default();
        let a = add(&mut doc, &mut h, line(1.0));
        let _b = add(&mut doc, &mut h, line(2.0));
        let item = doc.items[0].clone();
        h.commit(&mut doc, Edit::Remove { index: 0, item });
        assert_eq!(doc.items.len(), 1);
        h.undo(&mut doc);
        assert_eq!(doc.items[0].id, a);
    }

    #[test]
    fn a_new_edit_clears_the_redo_branch() {
        let mut doc = Document::new(10, 10);
        let mut h = History::default();
        add(&mut doc, &mut h, line(1.0));
        h.undo(&mut doc);
        assert!(h.can_redo());
        add(&mut doc, &mut h, line(2.0));
        assert!(!h.can_redo());
        assert!(h.can_undo());
    }
}
