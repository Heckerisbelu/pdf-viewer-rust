//! Links already on the pages.

use crate::doc::*;
use crate::{Editor, Link, LinkTarget};
use anyhow::Result;

/// The address if it is of a kind that is safe to offer, without surprises in it.
fn web_address(raw: &[u8]) -> Option<String> {
    let url = std::str::from_utf8(raw).ok()?.trim();
    let scheme = url.split_once(':')?.0.to_ascii_lowercase();
    let known = matches!(scheme.as_str(), "http" | "https" | "mailto");
    // Control and invisible characters could make the address look like another one.
    let plain = url.chars().all(|c| !c.is_control() && !c.is_whitespace() && !matches!(c as u32, 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0xFEFF));
    (known && plain && url.len() <= 2000).then(|| url.to_owned())
}

impl Editor {
    /// Links that lead to a page of this document or to a web or mail address. Other kinds,
    /// such as starting a program, are left out.
    pub fn links(&self, page: usize) -> Result<Vec<Link>> {
        let page = self.page_id(page)?;
        let geom = self.geom_of(page);
        let mut names = None;
        let mut out = vec![];
        for id in self.annot_ids(page) {
            let Some(d) = self.dict(id).filter(|d| get_name(&self.doc, d, b"Subtype") == Some(b"Link")) else { continue };
            let Some(r) = d.get(b"Rect").ok().and_then(|o| get_box(&self.doc, o)) else { continue };
            if get_int(&self.doc, d, b"F").unwrap_or(0) & 0b10_0010 != 0 {
                continue; // hidden
            }
            let action = get_dict(&self.doc, d, b"A");
            let target = if action.is_some_and(|a| get_name(&self.doc, a, b"S") == Some(b"URI")) {
                action.and_then(|a| get(&self.doc, a, b"URI")?.as_str().ok()).and_then(web_address).map(LinkTarget::Web)
            } else {
                let names = names.get_or_insert_with(|| self.named_dests());
                let id = self.target_page(d, names);
                id.and_then(|id| self.pages.iter().position(|p| *p == id)).map(LinkTarget::Page)
            };
            if let Some(target) = target {
                out.push(Link { rect: geom.rect_to_view(r[0], r[1], r[2], r[3]), target });
            }
        }
        Ok(out)
    }
}
