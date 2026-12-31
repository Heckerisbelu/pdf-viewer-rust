//! Opening, saving and defensive access to PDF objects. Files are untrusted:
//! every lookup tolerates missing, dangling, cyclic and wrongly typed values.

use crate::{Editor, ObjId, PageGeom};
use anyhow::{Context, Result, anyhow, bail};
use lopdf::{Dictionary, Document, Object, decode_text_string};
use std::collections::{HashMap, HashSet};

/// Highest object number accepted (the limit other readers use as well).
const MAX_OBJECT_NUMBER: u32 = 8_388_607;
const MAX_PAGES: usize = 200_000;
/// Longest parent chain followed in page and field trees.
pub(crate) const MAX_TREE_DEPTH: usize = 64;
pub(crate) const MAX_DECODED: usize = 256 * 1024 * 1024;
pub(crate) const INHERITED: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

/// Follows references; `None` for null and dangling values.
pub(crate) fn resolve<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Object> {
    doc.dereference(o).ok().map(|(_, o)| o).filter(|o| !o.is_null())
}

pub(crate) fn get<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    resolve(doc, d.get(key).ok()?)
}

/// The dictionary of a dictionary or stream object.
pub(crate) fn as_dict(o: &Object) -> Option<&Dictionary> {
    match o {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

pub(crate) fn as_dict_mut(o: &mut Object) -> Option<&mut Dictionary> {
    match o {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&mut s.dict),
        _ => None,
    }
}

pub(crate) fn get_dict<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    get(doc, d, key).and_then(as_dict)
}

pub(crate) fn get_array<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Vec<Object>> {
    get(doc, d, key)?.as_array().ok()
}

pub(crate) fn get_name<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    get(doc, d, key)?.as_name().ok()
}

pub(crate) fn number(o: &Object) -> Option<f32> {
    match o {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r as f32),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

pub(crate) fn get_num(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<f32> {
    get(doc, d, key).and_then(number)
}

pub(crate) fn get_int(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<i64> {
    match get(doc, d, key)? {
        Object::Integer(i) => Some(*i),
        Object::Real(r) => Some(*r as i64),
        _ => None,
    }
}

/// All numbers of an array; `None` if any element is not a number.
pub(crate) fn numbers(doc: &Document, o: &Object) -> Option<Vec<f32>> {
    resolve(doc, o)?.as_array().ok()?.iter().map(|v| resolve(doc, v).and_then(number)).collect()
}

pub(crate) fn get_nums(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<Vec<f32>> {
    numbers(doc, d.get(key).ok()?)
}

/// `[left, bottom, right, top]`, normalised; `None` if empty or malformed.
pub(crate) fn get_box(doc: &Document, o: &Object) -> Option<[f32; 4]> {
    let v = numbers(doc, o)?;
    let [a, b, c, d] = v.get(..4)?.try_into().ok()?;
    let r: [f32; 4] = [f32::min(a, c), f32::min(b, d), f32::max(a, c), f32::max(b, d)];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

pub(crate) fn decode_text(doc: &Document, o: &Object) -> Option<String> {
    let s = match resolve(doc, o)? {
        s @ Object::String(..) => {
            decode_text_string(s).unwrap_or_else(|_| String::from_utf8_lossy(s.as_str().unwrap_or_default()).into())
        }
        Object::Stream(s) => {
            let bytes = s.get_plain_content_with_limit(MAX_DECODED).ok()?;
            let o = Object::string_literal(bytes);
            decode_text_string(&o).ok()?
        }
        Object::Name(n) => String::from_utf8_lossy(n).into(),
        _ => return None,
    };
    Some(s.replace("\r\n", "\n").replace('\r', "\n"))
}

pub(crate) fn get_text(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<String> {
    decode_text(doc, d.get(key).ok()?)
}

pub(crate) fn reals(v: &[f32]) -> Object {
    Object::Array(v.iter().map(|x| Object::from(*x)).collect())
}

pub(crate) fn visit_refs(o: &Object, f: &mut impl FnMut(ObjId)) {
    match o {
        Object::Reference(id) => f(*id),
        Object::Array(a) => a.iter().for_each(|o| visit_refs(o, f)),
        Object::Dictionary(d) => d.iter().for_each(|(_, o)| visit_refs(o, f)),
        Object::Stream(s) => s.dict.iter().for_each(|(_, o)| visit_refs(o, f)),
        _ => {}
    }
}

/// Calls `f` on every reference inside `o`, which may replace it.
pub(crate) fn edit_refs(o: &mut Object, f: &mut impl FnMut(&mut Object)) {
    match o {
        Object::Reference(_) => f(o),
        Object::Array(a) => a.iter_mut().for_each(|o| edit_refs(o, f)),
        Object::Dictionary(d) => d.iter_mut().for_each(|(_, o)| edit_refs(o, f)),
        Object::Stream(s) => s.dict.iter_mut().for_each(|(_, o)| edit_refs(o, f)),
        _ => {}
    }
}

pub(crate) fn reachable(doc: &Document, mut todo: Vec<ObjId>) -> HashSet<ObjId> {
    let mut seen = HashSet::new();
    while let Some(id) = todo.pop() {
        if let Some(o) = doc.objects.get(&id)
            && seen.insert(id)
        {
            visit_refs(o, &mut |r| todo.push(r));
        }
    }
    seen
}

fn live_objects(doc: &Document) -> HashSet<ObjId> {
    let mut roots = vec![];
    doc.trailer.iter().for_each(|(_, o)| visit_refs(o, &mut |r| roots.push(r)));
    reachable(doc, roots)
}

/// Removes every object the document no longer uses.
pub(crate) fn collect_garbage(doc: &mut Document) {
    let live = live_objects(doc);
    doc.objects.retain(|id, _| live.contains(id));
}

/// Removes these objects and whatever only they used, unless still in use.
pub(crate) fn drop_orphans(doc: &mut Document, candidates: Vec<ObjId>) {
    if candidates.is_empty() {
        return;
    }
    let candidates = reachable(doc, candidates);
    let live = live_objects(doc);
    for id in candidates.difference(&live) {
        doc.objects.remove(id);
    }
}

/// Deletes objects and turns every reference to them into null, so that a later
/// object can never be mistaken for a deleted one.
pub(crate) fn remove_objects(doc: &mut Document, ids: &HashSet<ObjId>) {
    if ids.is_empty() {
        return;
    }
    doc.objects.retain(|id, _| !ids.contains(id));
    let mut clear = |o: &mut Object| {
        if o.as_reference().is_ok_and(|r| ids.contains(&r)) {
            *o = Object::Null;
        }
    };
    doc.objects.values_mut().for_each(|o| edit_refs(o, &mut clear));
    doc.trailer.iter_mut().for_each(|(_, o)| edit_refs(o, &mut clear));
}

pub(crate) fn add_object(doc: &mut Document, o: impl Into<Object>) -> Result<ObjId> {
    doc.try_add_object(o).map_err(|_| anyhow!("the document has too many objects"))
}

pub(crate) fn dict_mut(doc: &mut Document, id: ObjId) -> Result<&mut Dictionary> {
    doc.objects.get_mut(&id).and_then(as_dict_mut).ok_or_else(|| anyhow!("object {} is missing", id.0))
}

/// The entries of a name or number tree in order. `leaf` is `Names` or `Nums`.
pub(crate) fn tree_entries(doc: &Document, root: &Object, leaf: &[u8]) -> Vec<(Object, Object)> {
    const MAX_ENTRIES: usize = 1_000_000;
    let mut out = vec![];
    let mut seen = HashSet::new();
    let mut todo = vec![root];
    while let Some(node) = todo.pop() {
        if out.len() > MAX_ENTRIES || node.as_reference().is_ok_and(|id| !seen.insert(id)) {
            continue;
        }
        let Some(d) = resolve(doc, node).and_then(as_dict) else { continue };
        if let Some(pairs) = get_array(doc, d, leaf) {
            for [key, value] in pairs.as_chunks::<2>().0 {
                if let Some(key) = resolve(doc, key) {
                    out.push((key.clone(), value.clone()));
                }
            }
        }
        todo.extend(get_array(doc, d, b"Kids").into_iter().flatten().rev());
    }
    out
}

/// A tree of one node with these entries.
pub(crate) fn flat_tree(entries: Vec<(Object, Object)>, leaf: &str) -> Dictionary {
    let mut d = Dictionary::new();
    d.set(leaf, entries.into_iter().flat_map(|(k, v)| [k, v]).collect::<Vec<_>>());
    d
}

pub(crate) fn catalog_id(doc: &Document) -> Result<ObjId> {
    let root = doc.trailer.get(b"Root").context("the PDF has no document catalog")?;
    match doc.dereference(root) {
        Ok((Some(id), Object::Dictionary(_))) => Ok(id),
        _ => bail!("the PDF has no document catalog"),
    }
}

impl Editor {
    /// Opens unencrypted PDF bytes (see `pdf_render::normalize`).
    pub fn open(bytes: &[u8]) -> Result<Self> {
        let doc = Document::load_mem(bytes).context("this file could not be read as a PDF")?;
        if doc.was_encrypted() || doc.is_encrypted() {
            bail!("the PDF is encrypted");
        }
        Self::from_document(doc)
    }

    pub(crate) fn from_document(mut doc: Document) -> Result<Self> {
        let highest = doc.objects.keys().map(|id| id.0).max().unwrap_or(0);
        if highest > MAX_OBJECT_NUMBER || doc.objects.keys().any(|id| id.0 == 0) {
            bail!("the PDF uses invalid object numbers");
        }
        // Some files declare far more object numbers than they use. References to
        // unused numbers must stay unused, so never go below the highest of them.
        let mut max_ref = highest;
        for o in doc.objects.values() {
            visit_refs(o, &mut |r| {
                if r.0 <= MAX_OBJECT_NUMBER {
                    max_ref = max_ref.max(r.0)
                }
            });
        }
        doc.max_id = max_ref;
        let mut ed = Editor { doc, pages: vec![] };
        let clean = ed.load_page_tree()?;
        if !clean {
            let pages = ed.pages.clone();
            ed.set_pages(pages)?;
        }
        ed.separate_annotations()?;
        Ok(ed)
    }

    pub fn new_blank(width: f32, height: f32) -> Result<Self> {
        check_page_size(width, height)?;
        let mut doc = Document::with_version("1.7");
        let pages = add_object(&mut doc, Dictionary::new())?;
        let page = add_object(&mut doc, blank_page(width, height))?;
        let mut catalog = Dictionary::new();
        catalog.set("Type", "Catalog");
        catalog.set("Pages", pages);
        let root = add_object(&mut doc, catalog)?;
        doc.trailer.set("Root", root);
        let mut ed = Editor { doc, pages: vec![] };
        ed.set_pages(vec![page])?;
        Ok(ed)
    }

    pub fn to_bytes(&mut self) -> Result<Vec<u8>> {
        // Never write something that cannot be opened again.
        let root = self.catalog().and_then(|c| get_dict(&self.doc, c, b"Pages"));
        if root.is_none() || self.pages.iter().any(|p| self.dict(*p).is_none()) {
            bail!("this document is too damaged for this change");
        }
        let mut out = vec![];
        self.doc.save_to(&mut out).context("could not write the PDF")?;
        Ok(out)
    }

    /// Fills `self.pages`. Returns false if the tree needs rewriting because it holds
    /// inline pages or lists one page object several times.
    fn load_page_tree(&mut self) -> Result<bool> {
        let doc = &mut self.doc;
        let catalog = catalog_id(doc)?;
        let mut clean = true;
        // Objects with certain wrong types would be left out when writing.
        dict_mut(doc, catalog)?.set("Type", "Catalog");
        let root = dict_mut(doc, catalog)?.get(b"Pages").cloned().context("the PDF has no pages")?;
        let mut todo = vec![(root, None)];
        let mut nodes = HashSet::new();
        let mut leaves = HashSet::new();
        while let Some((entry, parent)) = todo.pop() {
            let (id, dict) = match doc.dereference(&entry) {
                Ok((Some(id), Object::Dictionary(d))) => (id, d.clone()),
                Ok((None, Object::Dictionary(d))) => {
                    let mut d = d.clone();
                    if let Some(p) = parent {
                        d.set("Parent", Object::Reference(p));
                    }
                    clean = false;
                    (add_object(doc, d.clone())?, d)
                }
                _ => continue,
            };
            let is_page = get_name(doc, &dict, b"Type") == Some(b"Page");
            match get_array(doc, &dict, b"Kids").filter(|_| !is_page) {
                Some(kids) => {
                    clean &= get_name(doc, &dict, b"Type") == Some(b"Pages");
                    if nodes.insert(id) {
                        todo.extend(kids.iter().rev().map(|k| (k.clone(), Some(id))));
                    }
                }
                // The root itself can only be a node, never a page.
                None if parent.is_none() => {}
                None => {
                    let id = if leaves.insert(id) {
                        id
                    } else {
                        clean = false;
                        add_object(doc, dict)?
                    };
                    if !is_page {
                        dict_mut(doc, id)?.set("Type", "Page");
                    }
                    self.pages.push(id);
                    if self.pages.len() > MAX_PAGES {
                        bail!("the PDF has too many pages");
                    }
                }
            }
        }
        if self.pages.is_empty() {
            bail!("the PDF has no pages");
        }
        Ok(clean)
    }

    /// Makes every annotation its own object that belongs to exactly one page.
    fn separate_annotations(&mut self) -> Result<()> {
        let mut seen = HashSet::new();
        for page in self.pages.clone() {
            let Some(mut list) = self.annot_array(page) else { continue };
            let mut changed = false;
            for entry in &mut list {
                let shared = match entry {
                    Object::Dictionary(_) => true,
                    Object::Reference(id) => !seen.insert(*id),
                    _ => false,
                };
                if !shared {
                    continue;
                }
                let Some(Object::Dictionary(d)) = resolve(&self.doc, entry) else { continue };
                if matches!(entry, Object::Reference(_)) && get_name(&self.doc, d, b"Subtype") == Some(b"Widget") {
                    continue;
                }
                let mut d = d.clone();
                d.set("P", Object::Reference(page));
                let id = add_object(&mut self.doc, d)?;
                seen.insert(id);
                *entry = Object::Reference(id);
                changed = true;
            }
            if changed {
                dict_mut(&mut self.doc, page)?.set("Annots", list);
            }
        }
        Ok(())
    }

    pub(crate) fn page_id(&self, page: usize) -> Result<ObjId> {
        self.pages.get(page).copied().ok_or_else(|| anyhow!("there is no page {}", page + 1))
    }

    pub(crate) fn catalog(&self) -> Option<&Dictionary> {
        self.dict(catalog_id(&self.doc).ok()?)
    }

    /// Changes a dictionary of the catalog in place, creating it if needed.
    pub(crate) fn edit_catalog_entry(&mut self, key: &str, f: impl FnOnce(&mut Dictionary)) -> Result<()> {
        let catalog = catalog_id(&self.doc)?;
        let entry = self.dict(catalog).and_then(|c| c.get(key.as_bytes()).ok());
        let id = entry.and_then(|o| self.doc.dereference(o).ok()).and_then(|(id, _)| id);
        let mut d = self.dict(catalog).and_then(|c| get_dict(&self.doc, c, key.as_bytes())).cloned().unwrap_or_default();
        f(&mut d);
        match id {
            Some(id) => self.doc.set_object(id, d),
            None => dict_mut(&mut self.doc, catalog)?.set(key, d),
        }
        Ok(())
    }

    pub(crate) fn dict(&self, id: ObjId) -> Option<&Dictionary> {
        self.doc.objects.get(&id).and_then(as_dict)
    }

    /// An inheritable page attribute as written (possibly a reference).
    pub(crate) fn inherited(&self, page: ObjId, key: &[u8]) -> Option<&Object> {
        let mut dict = self.dict(page)?;
        for _ in 0..MAX_TREE_DEPTH {
            if let Ok(o) = dict.get(key)
                && resolve(&self.doc, o).is_some()
            {
                return Some(o);
            }
            dict = get_dict(&self.doc, dict, b"Parent")?;
        }
        None
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn page_geom(&self, page: usize) -> Result<PageGeom> {
        Ok(self.geom_of(self.page_id(page)?))
    }

    pub(crate) fn geom_of(&self, id: ObjId) -> PageGeom {
        let get = |key: &[u8]| self.inherited(id, key).and_then(|o| get_box(&self.doc, o));
        let media = get(b"MediaBox").unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let mut b = media;
        if let Some(c) = get(b"CropBox") {
            let i = [c[0].max(media[0]), c[1].max(media[1]), c[2].min(media[2]), c[3].min(media[3])];
            if i[2] > i[0] && i[3] > i[1] {
                b = i;
            }
        }
        PageGeom { left: b[0], bottom: b[1], right: b[2], top: b[3], rotate: self.rotation_of(id) }
    }

    pub(crate) fn rotation_of(&self, id: ObjId) -> u16 {
        let degrees = self.inherited(id, b"Rotate").and_then(|o| resolve(&self.doc, o)).and_then(number);
        ((degrees.unwrap_or(0.0) as i64 / 90).rem_euclid(4) * 90) as u16
    }

    pub fn is_signed(&self) -> bool {
        self.doc.objects.values().filter_map(as_dict).any(|d| {
            get_dict(&self.doc, d, b"V").is_some_and(|v| v.has(b"ByteRange") && v.has(b"Contents"))
        })
    }

    /// The page's annotation list with references as written.
    pub(crate) fn annot_array(&self, page: ObjId) -> Option<Vec<Object>> {
        get_array(&self.doc, self.dict(page)?, b"Annots").cloned()
    }

    pub(crate) fn annot_ids(&self, page: ObjId) -> Vec<ObjId> {
        let mut seen = HashSet::new();
        let list = self.annot_array(page).unwrap_or_default();
        list.iter()
            .filter_map(|o| o.as_reference().ok())
            .filter(|id| self.dict(*id).is_some_and(|d| d.has(b"Subtype")) && seen.insert(*id))
            .collect()
    }

    /// Replaces the page's annotation list, leaving any array shared with other pages alone.
    pub(crate) fn edit_annots(&mut self, page: ObjId, f: impl FnOnce(&mut Vec<Object>)) -> Result<()> {
        let mut list = self.annot_array(page).unwrap_or_default();
        list.retain(|o| !o.is_null());
        f(&mut list);
        let d = dict_mut(&mut self.doc, page)?;
        if list.is_empty() {
            d.remove(b"Annots");
        } else {
            d.set("Annots", list);
        }
        Ok(())
    }

    /// Editing voids usage rights granted by Adobe servers; readers complain about
    /// a file that still claims them.
    pub(crate) fn drop_usage_rights(&mut self) {
        let Ok(id) = catalog_id(&self.doc) else { return };
        let Some(perms) = self.dict(id).and_then(|c| get_dict(&self.doc, c, b"Perms")) else { return };
        if !perms.has(b"UR3") && !perms.has(b"UR") {
            return;
        }
        let mut perms = perms.clone();
        perms.remove(b"UR3");
        perms.remove(b"UR");
        if let Ok(c) = dict_mut(&mut self.doc, id) {
            if perms.is_empty() {
                c.remove(b"Perms");
            } else {
                c.set("Perms", perms);
            }
        }
    }

    /// Gives the page its own direct copy of its resources and returns it with the
    /// category (e.g. `XObject`) also copied, ready for adding entries.
    pub(crate) fn own_resources(&mut self, page: ObjId, category: &str) -> Result<&mut Dictionary> {
        let mut res =
            self.inherited(page, b"Resources").and_then(|o| resolve(&self.doc, o)).and_then(as_dict).cloned().unwrap_or_default();
        let sub = get_dict(&self.doc, &res, category.as_bytes()).cloned().unwrap_or_default();
        res.set(category, sub);
        let d = dict_mut(&mut self.doc, page)?;
        d.set("Resources", res);
        d.get_mut(b"Resources")
            .and_then(Object::as_dict_mut)
            .and_then(|r| r.get_mut(category.as_bytes()))
            .and_then(Object::as_dict_mut)
            .map_err(|_| anyhow!("page resources are damaged"))
    }
}

pub(crate) fn check_page_size(w: f32, h: f32) -> Result<()> {
    // The limits every PDF reader supports.
    if !(3.0..=14400.0).contains(&w) || !(3.0..=14400.0).contains(&h) {
        bail!("page size must be between 3 and 14400 points");
    }
    Ok(())
}

pub(crate) fn blank_page(w: f32, h: f32) -> Dictionary {
    let mut d = Dictionary::new();
    d.set("Type", "Page");
    d.set("MediaBox", reals(&[0.0, 0.0, w, h]));
    d.set("Resources", Dictionary::new());
    d
}

/// Rewrites references through `map`; anything not in it becomes null.
pub(crate) fn remap(o: &mut Object, map: &HashMap<ObjId, ObjId>) {
    edit_refs(o, &mut |o| {
        *o = match o.as_reference().ok().and_then(|r| map.get(&r)) {
            Some(new) => Object::Reference(*new),
            None => Object::Null,
        };
    });
}
