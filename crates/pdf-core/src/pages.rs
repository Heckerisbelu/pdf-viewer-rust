//! Page order, rotation, and combining or splitting documents.

use crate::Editor;
use crate::ObjId;
use crate::doc::*;
use anyhow::{Result, bail};
use lopdf::{Dictionary, Object, text_string};
use std::collections::{HashMap, HashSet};

fn copy_missing(from: &Dictionary, to: &mut Dictionary) {
    for (k, v) in from.iter() {
        if !to.has(k) {
            to.set(k.clone(), v.clone());
        }
    }
}

impl Editor {
    /// Writes inherited attributes into the page itself.
    fn materialise(&mut self, page: ObjId) -> Result<()> {
        for key in INHERITED {
            if let Some(v) = self.inherited(page, key).cloned() {
                dict_mut(&mut self.doc, page)?.set(key, v);
            }
        }
        Ok(())
    }

    /// Makes `pages` the document's pages, in a single flat page tree.
    pub(crate) fn set_pages(&mut self, pages: Vec<ObjId>) -> Result<()> {
        for p in &pages {
            self.materialise(*p)?;
        }
        self.move_page_labels(&pages)?;
        let catalog = catalog_id(&self.doc)?;
        let old_root = self.dict(catalog).and_then(|c| c.get(b"Pages").ok()).cloned();
        let root = match old_root.as_ref().map(|o| self.doc.dereference(o)) {
            Some(Ok((Some(id), Object::Dictionary(_)))) => id,
            _ => add_object(&mut self.doc, Dictionary::new())?,
        };
        // Old inner nodes go away; pages all point at the root from now on.
        let mut nodes = HashSet::new();
        let mut todo = vec![root];
        while let Some(id) = todo.pop() {
            let Some(d) = self.dict(id) else { continue };
            if !nodes.insert(id) {
                continue;
            }
            let kids = get_array(&self.doc, d, b"Kids").map(|k| k.as_slice()).unwrap_or_default();
            for k in kids.iter().filter_map(|k| k.as_reference().ok()) {
                let is_node = self.dict(k).is_some_and(|d| {
                    d.has(b"Kids") && get_name(&self.doc, d, b"Type") != Some(b"Page")
                });
                if is_node {
                    todo.push(k);
                }
            }
        }
        nodes.remove(&root);
        let mut tree = Dictionary::new();
        tree.set("Type", "Pages");
        tree.set("Count", pages.len() as i64);
        tree.set("Kids", pages.iter().map(|p| Object::Reference(*p)).collect::<Vec<_>>());
        self.doc.set_object(root, tree);
        for p in &pages {
            dict_mut(&mut self.doc, *p)?.set("Parent", Object::Reference(root));
        }
        dict_mut(&mut self.doc, catalog)?.set("Pages", Object::Reference(root));
        remove_objects(&mut self.doc, &nodes);
        self.pages = pages;
        Ok(())
    }

    fn check_pages(&self, pages: &[usize]) -> Result<()> {
        if pages.is_empty() {
            bail!("no pages are selected");
        }
        for p in pages {
            self.page_id(*p)?;
        }
        Ok(())
    }

    /// Clockwise quarter turns; may be negative.
    pub fn rotate_pages(&mut self, pages: &[usize], quarter_turns: i32) -> Result<()> {
        self.check_pages(pages)?;
        for p in pages.iter().collect::<HashSet<_>>() {
            let id = self.page_id(*p)?;
            let turned = (self.rotation_of(id) as i64 / 90 + quarter_turns as i64).rem_euclid(4) * 90;
            dict_mut(&mut self.doc, id)?.set("Rotate", turned);
        }
        self.drop_usage_rights();
        Ok(())
    }

    /// Refuses to delete every page.
    pub fn delete_pages(&mut self, pages: &[usize]) -> Result<()> {
        self.check_pages(pages)?;
        let gone: HashSet<ObjId> = pages.iter().map(|p| self.pages[*p]).collect();
        let keep: Vec<ObjId> = self.pages.iter().filter(|p| !gone.contains(p)).copied().collect();
        if keep.is_empty() {
            bail!("a document needs at least one page");
        }
        let kept_annots: HashSet<ObjId> = keep.iter().flat_map(|p| self.annot_ids(*p)).collect();
        let mut dead: HashSet<ObjId> =
            gone.iter().flat_map(|p| self.annot_ids(*p)).filter(|a| !kept_annots.contains(a)).collect();
        let fields = self.prune_fields(|id, has_kids| has_kids || !dead.contains(&id))?;
        dead.extend(fields);
        dead.extend(&gone);
        self.spare(&mut dead, &keep);
        self.forget(&dead)?;
        let shared = self.resources_of(gone.iter().copied());
        for p in &keep {
            if !self.resources_of([*p]).is_disjoint(&shared) {
                self.drop_unused_resources(*p)?;
            }
        }
        self.set_pages(keep)?;
        self.finish_removal(&dead)
    }

    /// Damaged files list pages or the catalog among their fields and annotations.
    /// What holds the document together stays, whatever else it is said to be.
    fn spare(&self, dead: &mut HashSet<ObjId>, pages: &[ObjId]) {
        let Ok(catalog) = catalog_id(&self.doc) else { return };
        let tree = self.dict(catalog).and_then(|c| c.get(b"Pages").ok());
        let root = tree.and_then(|o| self.doc.dereference(o).ok()).and_then(|(id, _)| id);
        for id in pages.iter().chain([&catalog]).chain(&root) {
            dead.remove(id);
        }
    }

    fn finish_removal(&mut self, dead: &HashSet<ObjId>) -> Result<()> {
        remove_objects(&mut self.doc, dead);
        if self.acro_form().is_some_and(|f| f.has(b"CO")) {
            let order = self.acro_form().and_then(|f| get_array(&self.doc, f, b"CO")).cloned().unwrap_or_default();
            let order: Vec<Object> = order.into_iter().filter(|o| !o.is_null()).collect();
            self.edit_acro_form(|f| f.set("CO", order))?;
        }
        self.drop_usage_rights();
        collect_garbage(&mut self.doc);
        Ok(())
    }

    /// Removes fields from the form tree and returns the removed objects. `keep(id, has_kids)`
    /// decides for each node; parents that lose all their children go in any case.
    fn prune_fields(&mut self, keep: impl Fn(ObjId, bool) -> bool) -> Result<Vec<ObjId>> {
        let Some(form) = self.acro_form() else { return Ok(vec![]) };
        let top = get_array(&self.doc, form, b"Fields").cloned().unwrap_or_default();
        // Children before parents.
        let mut order = vec![];
        let mut seen = HashSet::new();
        let mut todo: Vec<ObjId> = top.iter().filter_map(|o| o.as_reference().ok()).collect();
        while let Some(id) = todo.pop() {
            let Some(d) = self.dict(id) else { continue };
            if !seen.insert(id) {
                continue;
            }
            order.push(id);
            let kids = get_array(&self.doc, d, b"Kids").map(|k| k.as_slice()).unwrap_or_default();
            todo.extend(kids.iter().filter_map(|o| o.as_reference().ok()));
        }
        let mut removed = HashSet::new();
        for id in order.into_iter().rev() {
            let Some(d) = self.dict(id) else { continue };
            let kids = get_array(&self.doc, d, b"Kids").filter(|k| !k.is_empty()).cloned();
            match kids {
                Some(kids) => {
                    let left: Vec<Object> = kids
                        .iter()
                        .filter(|o| o.as_reference().is_ok_and(|r| !removed.contains(&r) && self.dict(r).is_some()))
                        .cloned()
                        .collect();
                    if left.is_empty() || !keep(id, true) {
                        removed.insert(id);
                    } else if left.len() != kids.len() {
                        dict_mut(&mut self.doc, id)?.set("Kids", left);
                    }
                }
                None if !keep(id, false) => {
                    removed.insert(id);
                }
                None => {}
            }
        }
        if !removed.is_empty() {
            let left: Vec<Object> =
                top.into_iter().filter(|o| !o.as_reference().is_ok_and(|r| removed.contains(&r))).collect();
            self.edit_acro_form(|f| f.set("Fields", left))?;
        }
        Ok(removed.into_iter().collect())
    }

    /// Moves one page so that it ends up at index `to`.
    pub fn move_page(&mut self, from: usize, to: usize) -> Result<()> {
        self.check_pages(&[from, to])?;
        let mut order: Vec<usize> = (0..self.pages.len()).collect();
        let p = order.remove(from);
        order.insert(to, p);
        self.reorder_pages(&order)
    }

    /// Puts the pages in a new order, given as their present numbers.
    pub fn reorder_pages(&mut self, order: &[usize]) -> Result<()> {
        self.check_pages(order)?;
        if order.len() != self.pages.len() || order.iter().collect::<HashSet<_>>().len() != order.len() {
            bail!("the new order must have every page once");
        }
        self.set_pages(order.iter().map(|p| self.pages[*p]).collect())?;
        self.drop_usage_rights();
        Ok(())
    }

    pub fn insert_blank_page(&mut self, at: usize, width: f32, height: f32) -> Result<()> {
        check_page_size(width, height)?;
        self.insert_ids(at, |doc| Ok(vec![add_object(doc, blank_page(width, height))?]))?;
        Ok(())
    }

    fn insert_ids(
        &mut self,
        at: usize,
        make: impl FnOnce(&mut lopdf::Document) -> Result<Vec<ObjId>>,
    ) -> Result<usize> {
        if at > self.pages.len() {
            bail!("there is no position {} to insert pages at", at + 1);
        }
        let new = make(&mut self.doc)?;
        let count = new.len();
        let mut pages = self.pages.clone();
        // Detach the existing pages first, so that new ones inherit nothing from the tree.
        self.set_pages(pages.clone())?;
        pages.splice(at..at, new);
        self.set_pages(pages)?;
        self.drop_usage_rights();
        Ok(count)
    }

    /// Partial names of the form's top-level fields.
    fn field_names(&self) -> HashSet<String> {
        let fields = self.acro_form().and_then(|f| get_array(&self.doc, f, b"Fields"));
        fields
            .into_iter()
            .flatten()
            .filter_map(|o| get_text(&self.doc, as_dict(resolve(&self.doc, o)?)?, b"T"))
            .collect()
    }

    /// Inserts all pages of another document before index `at`; returns how many.
    pub fn insert_document(&mut self, at: usize, other: &Editor) -> Result<usize> {
        if at > self.pages.len() {
            bail!("there is no position {} to insert pages at", at + 1);
        }
        let mut src = Editor { doc: other.doc.clone(), pages: other.pages.clone() };
        src.ensure_field_appearances()?;
        src.detach_pages()?;
        let mut form = src.acro_form().cloned();
        let layers = get_dict(&src.doc, src.dict(catalog_id(&src.doc)?).unwrap_or(&Dictionary::new()), b"OCProperties").cloned();
        let mut fields = vec![];
        if let Some(f) = &form {
            fields = get_array(&src.doc, f, b"Fields").cloned().unwrap_or_default();
            fields.retain(|o| resolve(&src.doc, o).is_some_and(|o| as_dict(o).is_some()) && o.as_reference().is_ok());
            self.reconcile_fields(&mut src, f, &fields)?;
            // It may have renamed fonts in there.
            form = src.acro_form().cloned();
        }

        // Copy what the pages and fields use, under new object numbers.
        let mut roots = src.pages.clone();
        fields.iter().for_each(|o| visit_refs(o, &mut |r| roots.push(r)));
        if let Some(l) = &layers {
            visit_refs(&Object::Dictionary(l.clone()), &mut |r| roots.push(r));
        }
        if let Some(dr) = form.as_ref().and_then(|f| f.get(b"DR").ok()) {
            visit_refs(dr, &mut |r| roots.push(r));
        }
        let mut used: Vec<ObjId> = reachable(&src.doc, roots).into_iter().collect();
        used.sort_unstable();
        let mut map = HashMap::new();
        for id in &used {
            map.insert(*id, self.doc.try_new_object_id()?);
        }
        for id in &used {
            if let Some(mut o) = src.doc.objects.remove(id) {
                remap(&mut o, &map);
                self.doc.objects.insert(map[id], o);
            }
        }
        let new_pages: Vec<ObjId> = src.pages.iter().filter_map(|p| map.get(p).copied()).collect();
        let count = self.insert_ids(at, |_| Ok(new_pages))?;

        if !fields.is_empty() {
            fields.iter_mut().for_each(|o| remap(o, &map));
            let mut all = self.acro_form().and_then(|f| get_array(&self.doc, f, b"Fields")).cloned().unwrap_or_default();
            all.extend(fields);
            // `reconcile_fields` left every clashing resource under a new name.
            let mut resources = form.as_ref().and_then(|f| f.get(b"DR").ok()).cloned().unwrap_or(Object::Null);
            remap(&mut resources, &map);
            let resources = resolve(&self.doc, &resources).and_then(as_dict).cloned().unwrap_or_default();
            let mut merged =
                self.acro_form().and_then(|f| get_dict(&self.doc, f, b"DR")).cloned().unwrap_or_default();
            for (category, entries) in resources.iter() {
                let Some(new) = resolve(&self.doc, entries).and_then(as_dict) else { continue };
                let mut old = get_dict(&self.doc, &merged, category).cloned().unwrap_or_default();
                copy_missing(new, &mut old);
                merged.set(category.clone(), old);
            }
            self.edit_acro_form(|f| {
                f.set("Fields", all);
                if !merged.is_empty() {
                    f.set("DR", merged);
                }
            })?;
        }
        if let Some(l) = layers {
            let mut l = Object::Dictionary(l);
            remap(&mut l, &map);
            self.merge_layers(l)?;
        }
        Ok(count)
    }

    /// Cuts pages loose from this document's page tree and structure tree.
    fn detach_pages(&mut self) -> Result<()> {
        for p in self.pages.clone() {
            self.materialise(p)?;
        }
        for p in self.pages.clone() {
            let d = dict_mut(&mut self.doc, p)?;
            for key in ["Parent", "StructParents", "B", "PieceInfo"] {
                d.remove(key.as_bytes());
            }
            for a in self.annot_ids(p) {
                dict_mut(&mut self.doc, a)?.remove(b"StructParent");
            }
        }
        Ok(())
    }

    /// Prepares another document's fields for joining this one: unique names, and
    /// defaults that no longer depend on the other document's form dictionary.
    fn reconcile_fields(&self, src: &mut Editor, form: &Dictionary, fields: &[Object]) -> Result<()> {
        let mut names = self.field_names();
        names.extend(src.field_names());
        let own_names = self.field_names();
        for id in fields.iter().filter_map(|o| o.as_reference().ok()) {
            let Some(d) = src.dict(id) else { continue };
            let name = get_text(&src.doc, d, b"T");
            let defaults: Vec<(&[u8], Object)> = [b"DA".as_slice(), b"Q"]
                .into_iter()
                .filter(|k| !d.has(k))
                .filter_map(|k| Some((k, get(&src.doc, form, k)?.clone())))
                .collect();
            let d = dict_mut(&mut src.doc, id)?;
            for (k, v) in defaults {
                d.set(k, v);
            }
            if let Some(name) = name.filter(|n| own_names.contains(n)) {
                let new = unused_name(&name, &names);
                d.set("T", text_string(&new));
                names.insert(new);
            }
        }

        // A font name that means different fonts in the two documents gets renamed.
        let own = self.acro_form().and_then(|f| get_dict(&self.doc, f, b"DR")).and_then(|r| get_dict(&self.doc, r, b"Font"));
        let Some(own) = own else { return Ok(()) };
        let Some(dr) = get_dict(&src.doc, form, b"DR").cloned() else { return Ok(()) };
        let Some(mut fonts) = get_dict(&src.doc, &dr, b"Font").cloned() else { return Ok(()) };
        let describe = |doc, d: &Dictionary, k: &[u8]| {
            let f = get_dict(doc, d, k)?;
            Some((get_name(doc, f, b"BaseFont")?.to_vec(), get_name(doc, f, b"Encoding").map(<[u8]>::to_vec)))
        };
        let clashes: Vec<Vec<u8>> = fonts
            .iter()
            .map(|(k, _)| k.clone())
            .filter(|k| own.has(k) && describe(&self.doc, own, k) != describe(&src.doc, &fonts, k))
            .collect();
        let mut renamed = HashMap::new();
        for k in clashes {
            let old = String::from_utf8_lossy(&k).into_owned();
            let taken: HashSet<String> =
                own.iter().chain(fonts.iter()).map(|(k, _)| String::from_utf8_lossy(k).into_owned()).collect();
            let new = unused_name(&old, &taken);
            if let Some(v) = fonts.remove(&k) {
                fonts.set(new.clone(), v);
            }
            renamed.insert(old, new);
        }
        if renamed.is_empty() {
            return Ok(());
        }
        let mut dr = dr;
        dr.set("Font", fonts);
        src.edit_acro_form(|f| f.set("DR", dr))?;
        for o in src.doc.objects.values_mut() {
            let Some(d) = as_dict_mut(o) else { continue };
            let Ok(da) = d.get(b"DA").and_then(Object::as_str) else { continue };
            let text = String::from_utf8_lossy(da).into_owned();
            let new: Vec<String> = text
                .split_ascii_whitespace()
                .map(|t| match t.strip_prefix('/').and_then(|n| renamed.get(n)) {
                    Some(n) => format!("/{n}"),
                    None => t.into(),
                })
                .collect();
            d.set("DA", Object::string_literal(new.join(" ")));
        }
        Ok(())
    }

    /// Adds another document's optional content groups, keeping hidden layers hidden.
    fn merge_layers(&mut self, layers: Object) -> Result<()> {
        let Object::Dictionary(new) = layers else { return Ok(()) };
        let catalog = catalog_id(&self.doc)?;
        let own = self.dict(catalog).and_then(|c| get_dict(&self.doc, c, b"OCProperties")).cloned();
        let merged = match own {
            None => new,
            Some(mut own) => {
                let join = |a: &Dictionary, b: &Dictionary, key: &[u8]| {
                    let mut v = get_array(&self.doc, a, key).cloned().unwrap_or_default();
                    v.extend(get_array(&self.doc, b, key).cloned().unwrap_or_default());
                    v
                };
                let groups = join(&own, &new, b"OCGs");
                let mut d = get_dict(&self.doc, &own, b"D").cloned().unwrap_or_default();
                if let Some(nd) = get_dict(&self.doc, &new, b"D") {
                    for key in ["ON", "OFF", "Order", "RBGroups", "Locked"] {
                        let v = join(&d, nd, key.as_bytes());
                        if !v.is_empty() {
                            d.set(key, v);
                        }
                    }
                }
                own.set("OCGs", groups);
                own.set("D", d);
                own
            }
        };
        dict_mut(&mut self.doc, catalog)?.set("OCProperties", merged);
        Ok(())
    }

    /// New standalone document with only these pages, in this order.
    pub fn extract_pages(&self, pages: &[usize]) -> Result<Editor> {
        self.check_pages(pages)?;
        let mut out = Editor { doc: self.doc.clone(), pages: self.pages.clone() };
        out.detach_pages()?;
        let mut chosen = vec![];
        for p in pages {
            let id = out.page_id(*p)?;
            chosen.push(if chosen.contains(&id) { out.clone_page(id)? } else { id });
        }
        for p in &chosen {
            out.drop_unused_resources(*p)?;
        }

        // Keep only fields with a box on a chosen page.
        let kept: HashSet<ObjId> = chosen.iter().flat_map(|p| out.annot_ids(*p)).collect();
        let mut dead: HashSet<ObjId> = out.prune_fields(|id, has_kids| has_kids || kept.contains(&id))?.into_iter().collect();
        let selected: HashSet<ObjId> = chosen.iter().copied().collect();
        for p in out.pages.iter().filter(|p| !selected.contains(p)) {
            dead.insert(*p);
            dead.extend(out.annot_ids(*p));
        }
        dead.retain(|id| !kept.contains(id));
        out.spare(&mut dead, &chosen);

        // Everything else in the catalog (outline, names, attachments, structure, scripts)
        // describes the whole document.
        let catalog = catalog_id(&out.doc)?;
        const KEEP: [&[u8]; 9] = [
            b"Type", b"Version", b"Pages", b"AcroForm", b"OCProperties", b"Lang", b"ViewerPreferences", b"OutputIntents", b"PageLayout",
        ];
        let c = dict_mut(&mut out.doc, catalog)?;
        let extra: Vec<Vec<u8>> = c.iter().map(|(k, _)| k.clone()).filter(|k| !KEEP.contains(&k.as_slice())).collect();
        for k in extra {
            c.remove(&k);
        }
        let no_fields = out.acro_form().is_some_and(|f| get_array(&out.doc, f, b"Fields").is_none_or(|f| f.is_empty()));
        if no_fields {
            dict_mut(&mut out.doc, catalog)?.remove(b"AcroForm");
        } else if out.acro_form().is_some() {
            out.edit_acro_form(|f| {
                f.remove(b"XFA");
                f.remove(b"CO");
            })?;
        }
        out.set_pages(chosen)?;
        out.finish_removal(&dead)?;
        Ok(out)
    }

    /// A copy of a page with its own annotations and form fields.
    fn clone_page(&mut self, page: ObjId) -> Result<ObjId> {
        let Some(copy) = self.dict(page).cloned() else { bail!("the page is missing") };
        let new_page = add_object(&mut self.doc, copy)?;
        let old: Vec<ObjId> = self.annot_ids(page);
        let mut map = HashMap::new();
        for id in &old {
            let Some(d) = self.dict(*id).cloned() else { continue };
            map.insert(*id, add_object(&mut self.doc, d)?);
        }
        let mut names = self.field_names();
        let mut top_level = vec![];
        for id in &old {
            let Some(new) = map.get(id).copied() else { continue };
            let mut d = self.dict(new).cloned().unwrap_or_default();
            d.set("P", Object::Reference(new_page));
            for key in [b"Popup".as_slice(), b"IRT", b"Parent"] {
                if let Some(n) = d.get(key).and_then(Object::as_reference).ok().and_then(|r| map.get(&r)) {
                    d.set(key, Object::Reference(*n));
                }
            }
            if get_name(&self.doc, &d, b"Subtype") == Some(b"Widget") {
                if let Some(name) = get_text(&self.doc, &d, b"T") {
                    let n = unused_name(&name, &names);
                    d.set("T", text_string(&n));
                    names.insert(n);
                }
                match d.get(b"Parent").and_then(Object::as_reference) {
                    Ok(parent) if self.dict(parent).is_some() => {
                        let mut kids = get_array(&self.doc, self.dict(parent).unwrap_or(&d), b"Kids").cloned().unwrap_or_default();
                        kids.push(Object::Reference(new));
                        dict_mut(&mut self.doc, parent)?.set("Kids", kids);
                    }
                    _ => top_level.push(Object::Reference(new)),
                }
            }
            self.doc.set_object(new, d);
        }
        if !top_level.is_empty() && self.acro_form().is_some() {
            let mut fields = self.acro_form().and_then(|f| get_array(&self.doc, f, b"Fields")).cloned().unwrap_or_default();
            fields.extend(top_level);
            self.edit_acro_form(|f| f.set("Fields", fields))?;
        }
        let annots: Vec<Object> = old.iter().filter_map(|id| map.get(id)).map(|id| Object::Reference(*id)).collect();
        if !annots.is_empty() {
            dict_mut(&mut self.doc, new_page)?.set("Annots", annots);
        }
        Ok(new_page)
    }

    /// The objects these pages' resource dictionaries list.
    fn resources_of(&self, pages: impl IntoIterator<Item = ObjId>) -> HashSet<ObjId> {
        let mut out = HashSet::new();
        for p in pages {
            let list = self.inherited(p, b"Resources").and_then(|o| resolve(&self.doc, o)).and_then(as_dict);
            for (_, category) in list.into_iter().flat_map(|d| d.iter()) {
                if let Some(d) = resolve(&self.doc, category).and_then(as_dict) {
                    d.iter().for_each(|(_, o)| visit_refs(o, &mut |r| _ = out.insert(r)));
                }
            }
        }
        out
    }

    /// Some producers list every picture of the document in one resource dictionary that
    /// all pages share. Drops the resources this page does not mention.
    fn drop_unused_resources(&mut self, page: ObjId) -> Result<()> {
        self.materialise(page)?;
        let Some(d) = self.dict(page) else { return Ok(()) };
        let Some(resources) = get_dict(&self.doc, d, b"Resources") else { return Ok(()) };
        let parts = match d.get(b"Contents").ok().and_then(|o| resolve(&self.doc, o)) {
            Some(Object::Array(a)) => a.clone(),
            Some(s @ Object::Stream(_)) => vec![s.clone()],
            _ => vec![],
        };
        let mut names = HashSet::new();
        for p in &parts {
            let Some(Object::Stream(s)) = resolve(&self.doc, p) else { continue };
            // Unreadable content: keep everything rather than guess.
            let Ok(content) = s.get_plain_content_with_limit(MAX_DECODED) else { return Ok(()) };
            collect_names(&content, &mut names);
        }
        let mut kept = resources.clone();
        for category in ["XObject", "Properties", "Pattern", "Shading", "Font", "ExtGState", "ColorSpace"] {
            let Some(list) = get_dict(&self.doc, resources, category.as_bytes()) else { continue };
            let mut left = Dictionary::new();
            // Default colour spaces apply without being mentioned.
            for (k, v) in list.iter().filter(|(k, _)| names.contains(*k) || k.starts_with(b"Default")) {
                // Old-style forms and fonts without resources of their own draw with the page's.
                if let Some(d) = resolve(&self.doc, v).and_then(as_dict)
                    && matches!(get_name(&self.doc, d, b"Subtype"), Some(b"Form" | b"Type3"))
                    && !d.has(b"Resources")
                {
                    return Ok(());
                }
                left.set(k.clone(), v.clone());
            }
            if left.len() != list.len() {
                kept.set(category, left);
            }
        }
        if kept != *resources {
            dict_mut(&mut self.doc, page)?.set("Resources", kept);
        }
        Ok(())
    }
}

/// All name tokens in a content stream (a superset of the resources it uses).
pub(crate) fn collect_names(content: &[u8], names: &mut HashSet<Vec<u8>>) {
    let is_end = |b: u8| b.is_ascii_whitespace() || b == 0 || b"()<>[]{}/%".contains(&b);
    let hex = |b: Option<&u8>| (*b? as char).to_digit(16);
    let mut i = 0;
    while i < content.len() {
        i += 1;
        if content[i - 1] != b'/' {
            continue;
        }
        let mut name = vec![];
        while i < content.len() && !is_end(content[i]) {
            match (content[i], hex(content.get(i + 1)), hex(content.get(i + 2))) {
                (b'#', Some(a), Some(b)) => {
                    name.push((a * 16 + b) as u8);
                    i += 3;
                }
                (c, ..) => {
                    name.push(c);
                    i += 1;
                }
            }
        }
        names.insert(name);
    }
}

fn unused_name(name: &str, taken: &HashSet<String>) -> String {
    (2..).map(|n| format!("{name}_{n}")).find(|n| !taken.contains(n)).unwrap_or_else(|| name.into())
}
