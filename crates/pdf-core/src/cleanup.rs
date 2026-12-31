//! Keeps document-wide lists (bookmarks, named destinations, page labels, structure tree)
//! in step with the pages, so that nothing about a deleted page stays in the file.

use crate::doc::*;
use crate::{Editor, ObjId};
use anyhow::Result;
use lopdf::{Dictionary, Object};
use std::collections::{HashMap, HashSet};

const MAX_OUTLINE_DEPTH: usize = 32;
const MAX_STRUCTURE_DEPTH: usize = 128;

/// Named destinations by name.
pub(crate) type Names = HashMap<Vec<u8>, Object>;

/// A bookmark and the ones below it.
struct Mark {
    id: ObjId,
    below: Vec<Mark>,
}

/// How a page is numbered: style, prefix and number.
#[derive(Clone, PartialEq)]
struct Label(Option<Object>, Option<Object>, i64);

impl Editor {
    pub(crate) fn named_dests(&self) -> Names {
        let mut out = Names::new();
        let Some(catalog) = self.catalog() else { return out };
        for (name, dest) in get_dict(&self.doc, catalog, b"Dests").into_iter().flat_map(|d| d.iter()) {
            out.insert(name.clone(), dest.clone());
        }
        if let Some(root) = get_dict(&self.doc, catalog, b"Names").and_then(|n| n.get(b"Dests").ok()) {
            for (name, dest) in tree_entries(&self.doc, root, b"Names") {
                if let Ok(name) = name.as_str() {
                    out.insert(name.to_vec(), dest);
                }
            }
        }
        out
    }

    /// The page object a destination (explicit, named, or in a dictionary) points to.
    pub(crate) fn dest_page(&self, dest: &Object, names: &Names) -> Option<ObjId> {
        let mut dest = resolve(&self.doc, dest)?;
        // A name may lead to a dictionary, which holds the array.
        for _ in 0..4 {
            dest = match dest {
                Object::Array(a) => {
                    return match a.first()? {
                        Object::Reference(id) => Some(*id),
                        Object::Integer(n) => self.pages.get(usize::try_from(*n).ok()?).copied(),
                        _ => None,
                    };
                }
                Object::String(name, _) | Object::Name(name) => resolve(&self.doc, names.get(name)?)?,
                Object::Dictionary(d) => get(&self.doc, d, b"D")?,
                _ => return None,
            };
        }
        None
    }

    /// Where a bookmark or link leads: its `/Dest`, or that of a "go to" action.
    pub(crate) fn target_page(&self, d: &Dictionary, names: &Names) -> Option<ObjId> {
        if let Ok(dest) = d.get(b"Dest") {
            return self.dest_page(dest, names);
        }
        let action = get_dict(&self.doc, d, b"A").filter(|a| get_name(&self.doc, a, b"S") == Some(b"GoTo"))?;
        self.dest_page(action.get(b"D").ok()?, names)
    }

    /// Removes everything the document says about these pages and annotations, apart
    /// from the objects themselves.
    pub(crate) fn forget(&mut self, dead: &HashSet<ObjId>) -> Result<()> {
        let names = self.named_dests();
        self.prune_outline(dead, &names)?;
        self.prune_names(dead, &names)?;
        self.prune_structure(dead)?;
        let catalog = catalog_id(&self.doc)?;
        // Some programs keep a picture of the first page in here.
        let has_picture = self.catalog().and_then(|c| get(&self.doc, c, b"Metadata")).is_some_and(|m| match m {
            Object::Stream(s) => s
                .get_plain_content_with_limit(MAX_DECODED)
                .map_or(true, |c| c.windows(7).any(|w| w == b"xmpGImg")),
            _ => true,
        });
        let c = dict_mut(&mut self.doc, catalog)?;
        // Article threads name their parts; private data of other programs may hold a
        // complete copy of every page.
        c.remove(b"Threads");
        c.remove(b"PieceInfo");
        if has_picture {
            c.remove(b"Metadata");
        }
        for p in self.pages.clone() {
            let d = dict_mut(&mut self.doc, p)?;
            d.remove(b"B");
            d.remove(b"PieceInfo");
        }
        // The XML copy of the form has the fields of all pages.
        if self.acro_form().is_some_and(|f| f.has(b"XFA")) {
            self.edit_acro_form(|f| {
                f.remove(b"XFA");
            })?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ bookmarks

    fn read_marks(&self, first: Option<ObjId>, depth: usize, seen: &mut HashSet<ObjId>) -> Vec<Mark> {
        let mut out = vec![];
        let mut next = first.filter(|_| depth < MAX_OUTLINE_DEPTH);
        while let Some(id) = next {
            let Some(d) = self.dict(id).filter(|_| seen.insert(id)) else { break };
            let link = |key: &[u8]| d.get(key).and_then(Object::as_reference).ok();
            out.push(Mark { id, below: self.read_marks(link(b"First"), depth + 1, seen) });
            next = link(b"Next");
        }
        out
    }

    /// Drops bookmarks to dead pages; those below them move up a level.
    fn live_marks(&self, marks: Vec<Mark>, dead: &HashSet<ObjId>, names: &Names) -> Vec<Mark> {
        let mut out = vec![];
        for m in marks {
            let below = self.live_marks(m.below, dead, names);
            let page = self.dict(m.id).and_then(|d| self.target_page(d, names));
            if page.is_some_and(|p| dead.contains(&p)) {
                out.extend(below);
            } else {
                out.push(Mark { below, ..m });
            }
        }
        out
    }

    /// Links the bookmarks below `parent` to each other; returns how many are visible.
    fn write_marks(&mut self, parent: ObjId, marks: &[Mark]) -> Result<i64> {
        let mut shown = marks.len() as i64;
        for (i, m) in marks.iter().enumerate() {
            let closed = self.dict(m.id).and_then(|d| get_int(&self.doc, d, b"Count")).is_some_and(|n| n < 0);
            let below = self.write_marks(m.id, &m.below)?;
            let d = dict_mut(&mut self.doc, m.id)?;
            d.set("Parent", Object::Reference(parent));
            for (key, other) in [("Prev", i.checked_sub(1)), ("Next", Some(i + 1))] {
                match other.and_then(|n| marks.get(n)) {
                    Some(o) => d.set(key, Object::Reference(o.id)),
                    None => _ = d.remove(key.as_bytes()),
                }
            }
            if closed {
                d.set("Count", -below);
            } else {
                shown += below;
            }
        }
        let d = dict_mut(&mut self.doc, parent)?;
        match (marks.first(), marks.last()) {
            (Some(first), Some(last)) => {
                d.set("First", Object::Reference(first.id));
                d.set("Last", Object::Reference(last.id));
                d.set("Count", shown);
            }
            _ => {
                for key in ["First", "Last", "Count"] {
                    d.remove(key.as_bytes());
                }
            }
        }
        Ok(shown)
    }

    fn prune_outline(&mut self, dead: &HashSet<ObjId>, names: &Names) -> Result<()> {
        let Some(entry) = self.catalog().and_then(|c| c.get(b"Outlines").ok()) else { return Ok(()) };
        let root = entry.as_reference().ok().filter(|r| self.dict(*r).is_some());
        let first = root.and_then(|r| self.dict(r)?.get(b"First").and_then(Object::as_reference).ok());
        let mut seen = HashSet::from_iter(root);
        let marks = self.live_marks(self.read_marks(first, 0, &mut seen), dead, names);
        match root.filter(|_| !marks.is_empty()) {
            Some(root) => _ = self.write_marks(root, &marks)?,
            None => {
                let catalog = catalog_id(&self.doc)?;
                dict_mut(&mut self.doc, catalog)?.remove(b"Outlines");
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ names

    fn prune_names(&mut self, dead: &HashSet<ObjId>, names: &Names) -> Result<()> {
        let is_dead = |o: &Object| {
            o.as_reference().is_ok_and(|r| dead.contains(&r)) || self.dest_page(o, names).is_some_and(|p| dead.contains(&p))
        };
        let Some(catalog) = self.catalog() else { return Ok(()) };
        let mut trees = vec![];
        for key in ["Dests", "Pages", "Templates"] {
            let root = get_dict(&self.doc, catalog, b"Names").and_then(|n| n.get(key.as_bytes()).ok());
            let Some(root) = root else { continue };
            let mut entries = tree_entries(&self.doc, root, b"Names");
            let before = entries.len();
            entries.retain(|e| !is_dead(&e.1));
            if entries.len() != before {
                trees.push((key, flat_tree(entries, "Names")));
            }
        }
        let old_style: Vec<Vec<u8>> = get_dict(&self.doc, catalog, b"Dests")
            .into_iter()
            .flat_map(|d| d.iter())
            .filter(|(_, o)| is_dead(o))
            .map(|(k, _)| k.clone())
            .collect();
        if !trees.is_empty() {
            self.edit_catalog_entry("Names", |n| trees.into_iter().for_each(|(k, t)| n.set(k, t)))?;
        }
        if !old_style.is_empty() {
            self.edit_catalog_entry("Dests", |d| old_style.iter().for_each(|k| _ = d.remove(k)))?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ structure tree

    /// Cuts the content of dead pages and annotations out of the structure tree. Its
    /// elements can repeat the text they stand for.
    pub(crate) fn prune_structure(&mut self, dead: &HashSet<ObjId>) -> Result<()> {
        let Some(root) = self.catalog().and_then(|c| get_dict(&self.doc, c, b"StructTreeRoot")) else { return Ok(()) };
        let mut pruner = Pruner {
            ed: self,
            dead,
            // Only pages take text away from what surrounds them.
            strip: self.pages.iter().any(|p| dead.contains(p)),
            seen: HashSet::new(),
            kept: HashMap::new(),
        };
        let (kids, _) = pruner.kids(root, None, 0);
        let mut kept = pruner.kept;

        let is_kept = |o: &Object| o.as_reference().is_ok_and(|r| kept.contains_key(&r));
        let mut parents = vec![];
        for (key, value) in root.get(b"ParentTree").map(|t| tree_entries(&self.doc, t, b"Nums")).unwrap_or_default() {
            // Either one element, or a list with one for each piece of marked content.
            if is_kept(&value) {
                parents.push((key, value));
            } else if let Some(Object::Array(list)) = resolve(&self.doc, &value)
                && list.iter().any(is_kept)
            {
                let list: Vec<Object> = list.iter().map(|o| if is_kept(o) { o.clone() } else { Object::Null }).collect();
                parents.push((key, list.into()));
            }
        }
        let mut ids = root.get(b"IDTree").map(|t| tree_entries(&self.doc, t, b"Names")).unwrap_or_default();
        ids.retain(|(_, o)| o.as_reference().is_ok_and(|r| kept.get(&r).is_some_and(|d| d.has(b"ID"))));

        let mut new_root = root.clone();
        new_root.remove(b"AF");
        new_root.set("K", kids);
        new_root.set("ParentTree", flat_tree(parents, "Nums"));
        if ids.is_empty() {
            new_root.remove(b"IDTree");
        } else {
            new_root.set("IDTree", flat_tree(ids, "Names"));
        }
        let is_element = |d: &Dictionary| {
            d.has(b"S") && d.get(b"P").is_ok_and(|p| p.as_reference().is_ok()) && d.get(b"Subtype").is_err()
        };
        let gone: HashSet<ObjId> = self
            .doc
            .objects
            .iter()
            .filter(|(id, o)| !kept.contains_key(id) && o.as_dict().is_ok_and(is_element))
            .map(|(id, _)| *id)
            .collect();
        for (id, d) in kept.drain() {
            self.doc.set_object(id, d);
        }
        self.edit_catalog_entry("StructTreeRoot", |r| *r = new_root)?;
        remove_objects(&mut self.doc, &gone);
        Ok(())
    }

    // ------------------------------------------------------------ page labels

    fn page_labels(&self) -> Option<HashMap<ObjId, Label>> {
        let entries = tree_entries(&self.doc, self.catalog()?.get(b"PageLabels").ok()?, b"Nums");
        let mut starts: Vec<(usize, &Dictionary)> = entries
            .iter()
            .filter_map(|(k, v)| Some((usize::try_from(k.as_i64().ok()?).ok()?, resolve(&self.doc, v)?.as_dict().ok()?)))
            .collect();
        starts.sort_by_key(|s| s.0);
        let mut out = HashMap::new();
        for (i, page) in self.pages.iter().enumerate() {
            let Some((first, d)) = starts[..starts.partition_point(|s| s.0 <= i)].last() else { continue };
            let number = get_int(&self.doc, d, b"St").unwrap_or(1).saturating_add((i - first) as i64);
            out.insert(*page, Label(get(&self.doc, d, b"S").cloned(), get(&self.doc, d, b"P").cloned(), number));
        }
        Some(out)
    }

    /// Lets every page keep its label when the page order becomes `pages`. New pages get
    /// their position. Call while `self.pages` still has the old order.
    pub(crate) fn move_page_labels(&mut self, pages: &[ObjId]) -> Result<()> {
        if self.pages == pages {
            return Ok(());
        }
        let Some(labels) = self.page_labels() else { return Ok(()) };
        let mut entries = vec![];
        let mut next = None;
        for (i, p) in pages.iter().enumerate() {
            let label = labels.get(p).cloned().unwrap_or(Label(Some("D".into()), None, i as i64 + 1));
            if next.as_ref() != Some(&label) {
                let mut d = Dictionary::new();
                for (key, v) in [("S", &label.0), ("P", &label.1)] {
                    if let Some(v) = v {
                        d.set(key, v.clone());
                    }
                }
                d.set("St", label.2.max(1));
                entries.push((Object::from(i as i64), Object::Dictionary(d)));
            }
            next = Some(Label(label.0, label.1, label.2.saturating_add(1)));
        }
        let catalog = catalog_id(&self.doc)?;
        dict_mut(&mut self.doc, catalog)?.set("PageLabels", flat_tree(entries, "Nums"));
        Ok(())
    }
}

/// Copies the live part of a structure tree.
struct Pruner<'a> {
    ed: &'a Editor,
    dead: &'a HashSet<ObjId>,
    strip: bool,
    seen: HashSet<ObjId>,
    kept: HashMap<ObjId, Dictionary>,
}

impl Pruner<'_> {
    /// The live children of an element, and whether any were lost.
    fn kids(&mut self, d: &Dictionary, page: Option<ObjId>, depth: usize) -> (Vec<Object>, bool) {
        let doc = &self.ed.doc;
        let list = match d.get(b"K") {
            // Keep the reference to a single element; `resolve` would lose it.
            Ok(k) => match resolve(doc, k) {
                Some(Object::Array(a)) => a.clone(),
                Some(_) => vec![k.clone()],
                None => vec![],
            },
            Err(_) => vec![],
        };
        let (mut out, mut lost) = (vec![], false);
        for k in &list {
            let (kid, some_lost) = self.kid(k, page, depth);
            out.extend(kid);
            lost |= some_lost;
        }
        (out, lost)
    }

    fn kid(&mut self, o: &Object, page: Option<ObjId>, depth: usize) -> (Option<Object>, bool) {
        const GONE: (Option<Object>, bool) = (None, true);
        let ed = self.ed;
        let d = match resolve(&ed.doc, o) {
            // Marked content of the element's page.
            Some(Object::Integer(_)) if page.is_some_and(|p| !self.dead.contains(&p)) => return (Some(o.clone()), false),
            Some(Object::Dictionary(d)) if depth < MAX_STRUCTURE_DEPTH => d,
            _ => return GONE,
        };
        let page = d.get(b"Pg").and_then(Object::as_reference).ok().or(page);
        let on_dead_page = page.is_some_and(|p| self.dead.contains(&p));
        if matches!(get_name(&ed.doc, d, b"Type"), Some(b"MCR" | b"OBJR")) {
            let object_gone = d.get(b"Obj").and_then(Object::as_reference).is_ok_and(|r| self.dead.contains(&r));
            return if on_dead_page || object_gone { GONE } else { (Some(o.clone()), false) };
        }
        let id = o.as_reference().ok();
        if id.is_some_and(|id| !self.seen.insert(id)) {
            return GONE;
        }
        let (kids, lost) = self.kids(d, page, depth + 1);
        if kids.is_empty() && (lost || on_dead_page) {
            return GONE;
        }
        let mut d = d.clone();
        // Without a page there is no telling what the text belongs to.
        if self.strip && (lost || (kids.is_empty() && page.is_none())) {
            for key in ["ActualText", "Alt", "E", "T", "ID", "A", "AF"] {
                d.remove(key.as_bytes());
            }
        }
        if on_dead_page {
            d.remove(b"Pg");
        }
        if !kids.is_empty() {
            d.set("K", kids);
        }
        match id {
            Some(id) => {
                self.kept.insert(id, d);
                (Some(o.clone()), lost)
            }
            None => (Some(Object::Dictionary(d)), lost),
        }
    }
}
