//! Interactive form fields: reading, filling and drawing them.
//!
//! A field may be split over several objects: attributes inherit from parents, and one
//! field can have several widgets (its boxes on the pages) as children.

use crate::appearance::*;
use crate::doc::*;
use crate::fonts::{self, Glyph, Typeset};
use crate::{Editor, FieldKind, FieldValue, FormWidget, ObjId};
use anyhow::{Result, bail};
use lopdf::{Dictionary, Object, text_string};

const READ_ONLY: i64 = 1;
const MULTILINE: i64 = 1 << 12;
const PASSWORD: i64 = 1 << 13;
const NO_TOGGLE_TO_OFF: i64 = 1 << 14;
const RADIO: i64 = 1 << 15;
const PUSH_BUTTON: i64 = 1 << 16;
const COMBO: i64 = 1 << 17;
const EDITABLE: i64 = 1 << 18;
const COMB: i64 = 1 << 24;
const RADIOS_IN_UNISON: i64 = 1 << 25;

const ANNOT_HIDDEN: i64 = (1 << 1) | (1 << 5);
const ANNOT_READ_ONLY: i64 = 1 << 6;

const LEADING: f32 = 1.15;

/// How to draw a widget.
enum Look<'a> {
    Text(&'a str),
    /// Displayed option labels and the selected one.
    List(&'a [String], Option<usize>),
}

impl Editor {
    /// The field and its ancestors, nearest first.
    fn field_chain(&self, id: ObjId) -> Vec<ObjId> {
        let mut chain = vec![id];
        while let Some(parent) = self
            .dict(chain[chain.len() - 1])
            .and_then(|d| d.get(b"Parent").and_then(Object::as_reference).ok())
            .filter(|p| self.dict(*p).is_some() && !chain.contains(p) && chain.len() < MAX_TREE_DEPTH)
        {
            chain.push(parent);
        }
        chain
    }

    fn field_attr(&self, id: ObjId, key: &[u8]) -> Option<&Object> {
        self.field_chain(id).into_iter().find_map(|f| get(&self.doc, self.dict(f)?, key))
    }

    fn field_int(&self, id: ObjId, key: &[u8]) -> Option<i64> {
        self.field_attr(id, key)?.as_i64().ok()
    }

    fn field_flags(&self, id: ObjId) -> i64 {
        self.field_int(id, b"Ff").unwrap_or(0)
    }

    /// The object that carries the field's name and value.
    fn field_node(&self, id: ObjId) -> ObjId {
        self.field_chain(id).into_iter().find(|f| self.dict(*f).is_some_and(|d| d.has(b"T"))).unwrap_or(id)
    }

    fn field_name(&self, id: ObjId) -> String {
        let chain = self.field_chain(id);
        let mut parts: Vec<String> =
            chain.iter().filter_map(|f| get_text(&self.doc, self.dict(*f)?, b"T")).collect();
        parts.reverse();
        parts.join(".")
    }

    pub(crate) fn acro_form(&self) -> Option<&Dictionary> {
        get_dict(&self.doc, self.dict(catalog_id(&self.doc).ok()?)?, b"AcroForm")
    }

    /// Changes the form dictionary, creating it if needed.
    pub(crate) fn edit_acro_form(&mut self, f: impl FnOnce(&mut Dictionary)) -> Result<()> {
        self.edit_catalog_entry("AcroForm", f)
    }

    fn is_widget(&self, id: ObjId) -> bool {
        self.dict(id).and_then(|d| get_name(&self.doc, d, b"Subtype")) == Some(b"Widget")
    }

    fn all_widgets(&self) -> Vec<ObjId> {
        self.pages.iter().flat_map(|p| self.annot_ids(*p)).filter(|id| self.is_widget(*id)).collect()
    }

    fn field_kind(&self, id: ObjId) -> FieldKind {
        let flags = self.field_flags(id);
        let has = |f: i64| flags & f != 0;
        match self.field_attr(id, b"FT").and_then(|o| o.as_name().ok()) {
            Some(b"Tx") => FieldKind::Text {
                multiline: has(MULTILINE),
                password: has(PASSWORD),
                max_len: self.field_int(id, b"MaxLen").and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0),
            },
            Some(b"Btn") if has(PUSH_BUTTON) => FieldKind::Unsupported,
            Some(b"Btn") if has(RADIO) => FieldKind::Radio,
            Some(b"Btn") => FieldKind::CheckBox,
            Some(b"Ch") => FieldKind::Choice {
                options: self.field_options(id).into_iter().map(|o| o.1).collect(),
                editable: has(COMBO) && has(EDITABLE),
            },
            _ => FieldKind::Unsupported,
        }
    }

    /// (stored value, label) of each option.
    fn field_options(&self, id: ObjId) -> Vec<(String, String)> {
        let Some(list) = self.field_attr(id, b"Opt").and_then(|o| o.as_array().ok()) else { return vec![] };
        list.iter()
            .filter_map(|o| match resolve(&self.doc, o)? {
                Object::Array(pair) => {
                    Some((decode_text(&self.doc, pair.first()?)?, decode_text(&self.doc, pair.get(1)?)?))
                }
                _ => decode_text(&self.doc, o).map(|s| (s.clone(), s)),
            })
            .collect()
    }

    /// The field's stored value as text; the first one if several are selected.
    fn stored_value(&self, id: ObjId) -> String {
        let value = match self.field_attr(id, b"V") {
            Some(Object::Array(a)) => a.first(),
            v => v,
        };
        value.and_then(|v| decode_text(&self.doc, v)).unwrap_or_default()
    }

    /// Name of the "on" state of a check box or radio button.
    fn on_state(&self, id: ObjId) -> Option<Vec<u8>> {
        let n = get_dict(&self.doc, get_dict(&self.doc, self.dict(id)?, b"AP")?, b"N")?;
        // A stream here means the button has no separate states.
        n.iter().find(|(k, v)| k.as_slice() != b"Off" && matches!(resolve(&self.doc, v), Some(Object::Stream(_)))).map(|(k, _)| k.clone())
    }

    fn is_checked(&self, id: ObjId) -> bool {
        match self.dict(id).and_then(|d| get_name(&self.doc, d, b"AS")) {
            Some(state) => state != b"Off",
            None => {
                let value = self.field_attr(id, b"V").and_then(|v| v.as_name().ok());
                value.is_some_and(|v| v != b"Off" && self.on_state(id).is_none_or(|on| on == v))
            }
        }
    }

    pub fn form_widgets(&self, page: usize) -> Result<Vec<FormWidget>> {
        let page = self.page_id(page)?;
        let geom = self.geom_of(page);
        let mut out = vec![];
        for id in self.annot_ids(page) {
            let Some(d) = self.dict(id).filter(|_| self.is_widget(id)) else { continue };
            let flags = get_int(&self.doc, d, b"F").unwrap_or(0);
            let Some(r) = d.get(b"Rect").ok().and_then(|o| get_box(&self.doc, o)) else { continue };
            if flags & ANNOT_HIDDEN != 0 {
                continue;
            }
            let kind = self.field_kind(id);
            let value = match &kind {
                FieldKind::Text { .. } => FieldValue::Text(self.stored_value(id)),
                FieldKind::CheckBox | FieldKind::Radio => FieldValue::Checked(self.is_checked(id)),
                FieldKind::Choice { .. } => {
                    let v = self.stored_value(id);
                    let label = self.field_options(id).into_iter().find(|o| o.0 == v).map(|o| o.1);
                    FieldValue::Choice(label.unwrap_or(v))
                }
                FieldKind::Unsupported => FieldValue::Text(String::new()),
            };
            out.push(FormWidget {
                id,
                name: self.field_name(id),
                rect: geom.rect_to_view(r[0], r[1], r[2], r[3]),
                kind,
                value,
                read_only: self.field_flags(id) & READ_ONLY != 0 || flags & ANNOT_READ_ONLY != 0,
            });
        }
        Ok(out)
    }

    pub fn set_field(&mut self, widget: ObjId, value: &FieldValue) -> Result<()> {
        if !self.is_widget(widget) {
            bail!("the form field no longer exists");
        }
        let flags = self.field_flags(widget);
        let annot_flags = self.dict(widget).and_then(|d| get_int(&self.doc, d, b"F")).unwrap_or(0);
        if flags & READ_ONLY != 0 || annot_flags & ANNOT_READ_ONLY != 0 {
            bail!("this form field is read-only");
        }
        // Every box that shows this field, including separate fields of the same name.
        let node = self.field_node(widget);
        let name = self.field_name(widget);
        let kind = self.field_kind(widget);
        let same_kind = |k: &FieldKind| std::mem::discriminant(k) == std::mem::discriminant(&kind);
        let mut targets = self.all_widgets();
        targets.retain(|w| {
            *w == widget
                || self.field_node(*w) == node
                || (!name.is_empty() && self.field_name(*w) == name && same_kind(&self.field_kind(*w)))
        });

        let mut selected = None;
        let mut states = vec![];
        let stored: Option<Object> = match (&kind, value) {
            (FieldKind::Text { multiline, max_len, .. }, FieldValue::Text(text)) => {
                let text = if *multiline { text.clone() } else { text.replace("\r\n", " ").replace(['\n', '\r'], " ") };
                if let Some(max) = max_len
                    && text.chars().count() > *max
                {
                    bail!("this field takes at most {max} characters");
                }
                fonts::check(&text)?;
                (!text.is_empty()).then(|| text_string(&text))
            }
            (FieldKind::Choice { editable, .. }, FieldValue::Choice(label)) => {
                let options = self.field_options(widget);
                selected = options.iter().position(|o| o.1 == *label);
                let stored = match selected {
                    Some(i) => options[i].0.clone(),
                    None if *editable || label.is_empty() => label.clone(),
                    None => bail!("“{label}” is not one of this field's options"),
                };
                fonts::check(label)?;
                (!label.is_empty()).then(|| text_string(&stored))
            }
            (FieldKind::CheckBox | FieldKind::Radio, FieldValue::Checked(on)) => {
                let radio = kind == FieldKind::Radio;
                if radio && !on && flags & NO_TOGGLE_TO_OFF != 0 {
                    bail!("a selected radio button can only be changed by choosing another one");
                }
                for w in &targets {
                    if self.on_state(*w).is_none() {
                        self.draw_button(*w)?;
                    }
                }
                let Some(state) = self.on_state(widget) else { bail!("the button's appearance is damaged") };
                let together = !radio || flags & RADIOS_IN_UNISON != 0;
                for w in &targets {
                    let hit = *w == widget || (together && self.on_state(*w).as_ref() == Some(&state));
                    let own = self.on_state(*w).filter(|_| *on && hit);
                    states.push((*w, own.unwrap_or(b"Off".to_vec())));
                }
                Some(Object::Name(if *on { state } else { b"Off".to_vec() }))
            }
            (FieldKind::Unsupported, _) => bail!("this kind of form field cannot be filled in"),
            _ => bail!("the value does not fit this form field"),
        };

        let mut nodes: Vec<ObjId> = targets.iter().map(|w| self.field_node(*w)).collect();
        nodes.sort_unstable();
        nodes.dedup();
        let mut old = vec![];
        for id in targets.iter().chain(&nodes) {
            let d = dict_mut(&mut self.doc, *id)?;
            for key in ["V", "RV", "I"] {
                if let Some(o) = d.remove(key.as_bytes()) {
                    visit_refs(&o, &mut |r| old.push(r));
                }
            }
        }
        for id in nodes {
            let d = dict_mut(&mut self.doc, id)?;
            // An explicit empty value also hides one inherited from a parent.
            d.set("V", stored.clone().unwrap_or_else(|| Object::string_literal("")));
            if let Some(i) = selected {
                d.set("I", vec![Object::from(i as i64)]);
            }
        }
        self.ensure_field_appearances()?;
        for (w, state) in states {
            dict_mut(&mut self.doc, w)?.set("AS", Object::Name(state));
        }
        if !matches!(kind, FieldKind::CheckBox | FieldKind::Radio) {
            for w in targets {
                old.extend(self.draw_value(w)?);
            }
        }
        drop_orphans(&mut self.doc, old);
        // The XML copy of the form would now contradict the fields.
        if self.acro_form().is_some_and(|f| f.has(b"XFA")) {
            self.edit_acro_form(|f| {
                f.remove(b"XFA");
            })?;
            collect_garbage(&mut self.doc);
        }
        self.drop_usage_rights();
        Ok(())
    }

    /// Draws every field the file left for the reader to draw.
    pub(crate) fn ensure_field_appearances(&mut self) -> Result<()> {
        let outdated =
            self.acro_form().and_then(|f| get(&self.doc, f, b"NeedAppearances")).is_some_and(|o| o.as_bool().unwrap_or(false));
        let mut old = vec![];
        for w in self.all_widgets() {
            match self.field_kind(w) {
                FieldKind::Text { .. } | FieldKind::Choice { .. } => {
                    let missing = self.dict(w).is_none_or(|d| self.normal_appearance(d).is_none());
                    if missing || (outdated && fonts::check(&self.stored_value(w)).is_ok()) {
                        old.extend(self.draw_value(w)?);
                    }
                }
                FieldKind::CheckBox | FieldKind::Radio => {
                    let checked = self.is_checked(w);
                    if self.on_state(w).is_none() {
                        self.draw_button(w)?;
                    }
                    if self.dict(w).is_some_and(|d| !d.has(b"AS")) {
                        let on = self.on_state(w).filter(|_| checked).unwrap_or(b"Off".to_vec());
                        dict_mut(&mut self.doc, w)?.set("AS", Object::Name(on));
                    }
                }
                FieldKind::Unsupported => {}
            }
        }
        drop_orphans(&mut self.doc, old);
        if self.acro_form().is_some_and(|f| f.has(b"NeedAppearances")) {
            self.edit_acro_form(|f| {
                f.remove(b"NeedAppearances");
            })?;
        }
        Ok(())
    }

    fn default_appearance(&self, id: ObjId) -> DefaultAppearance {
        let da = self.field_attr(id, b"DA").or_else(|| get(&self.doc, self.acro_form()?, b"DA"));
        DefaultAppearance::parse(da.and_then(|o| o.as_str().ok()).unwrap_or_default())
    }

    /// The form's own font if its encoding is known to match ours for this text.
    fn form_font(&self, name: &str, text: &str) -> Font {
        let plain_only = text.chars().all(|c| c.is_ascii() || win_ansi(c).is_none());
        let find = || -> Option<Font> {
            let fonts = get_dict(&self.doc, get_dict(&self.doc, self.acro_form()?, b"DR")?, b"Font")?;
            let object = fonts.get(name.as_bytes()).ok()?;
            let d = as_dict(resolve(&self.doc, object)?)?;
            let base = String::from_utf8_lossy(get_name(&self.doc, d, b"BaseFont")?);
            let simple = matches!(get_name(&self.doc, d, b"Subtype")?, b"Type1" | b"TrueType");
            if !simple || base.contains('+') || base.contains("Symbol") || base.contains("Dingbats") {
                return None;
            }
            if !plain_only && get_name(&self.doc, d, b"Encoding") != Some(b"WinAnsiEncoding") {
                return None;
            }
            let mut widths = if base.contains("Courier") { [600.0; 256] } else { helvetica_widths() };
            if let (Some(first), Some(list)) = (get_int(&self.doc, d, b"FirstChar"), get_nums(&self.doc, d, b"Widths")) {
                let first = usize::try_from(first).ok()?;
                for (i, w) in list.iter().enumerate().filter(|(_, w)| **w > 0.0) {
                    if let Some(slot) = widths.get_mut(first + i) {
                        *slot = *w;
                    }
                }
            }
            Some(Font { name: name.into(), object: object.clone(), widths })
        };
        find().unwrap_or_else(|| Font { name: "PEHelv".into(), ..Font::helvetica() })
    }

    /// Canvas with the widget's background and border drawn, plus its size, border
    /// width and rotation.
    fn widget_canvas(&self, d: &Dictionary, round: bool) -> Option<(Canvas, f32, f32, f32, u16)> {
        let r = get_box(&self.doc, d.get(b"Rect").ok()?)?;
        let mk = get_dict(&self.doc, d, b"MK");
        let rotate = mk.and_then(|m| get_int(&self.doc, m, b"R")).unwrap_or(0).div_euclid(90).rem_euclid(4) as u16 * 90;
        let (mut w, mut h) = (r[2] - r[0], r[3] - r[1]);
        if rotate % 180 == 90 {
            std::mem::swap(&mut w, &mut h);
        }
        let color = |key: &[u8]| components_to_rgb(&get_nums(&self.doc, mk?, key)?);
        let bs = get_dict(&self.doc, d, b"BS");
        let border = color(b"BC");
        let width = match border {
            Some(_) => bs.and_then(|b| get_num(&self.doc, b, b"W")).unwrap_or(1.0).clamp(0.0, w.min(h) / 2.0),
            None => 0.0,
        };
        let mut c = Canvas::default();
        let i = width / 2.0;
        let shape = |c: &mut Canvas| {
            if round {
                let rad = w.min(h) / 2.0 - i;
                c.ellipse(w / 2.0 - rad, h / 2.0 - rad, w / 2.0 + rad, h / 2.0 + rad);
            } else {
                c.op(&[i, i, w - width, h - width], "re");
            }
        };
        if let Some(bg) = color(b"BG") {
            c.fill_color(bg);
            shape(&mut c);
            c.raw("f");
        }
        if let Some(bc) = border.filter(|_| width > 0.0) {
            c.stroke_color(bc);
            c.op(&[width], "w");
            if bs.and_then(|b| get_name(&self.doc, b, b"S")) == Some(b"U") {
                c.op(&[0.0, i], "m");
                c.op(&[w, i], "l");
            } else {
                shape(&mut c);
            }
            c.raw("S");
        }
        Some((c, w, h, width, rotate))
    }

    /// Draws a text or choice widget from the field's current value, leaving out
    /// characters no font has. Returns the replaced parts, for `drop_orphans`.
    fn draw_value(&mut self, id: ObjId) -> Result<Vec<ObjId>> {
        let value = self.stored_value(id);
        match self.field_kind(id) {
            FieldKind::Text { password, .. } => {
                let text = if password { "*".repeat(value.chars().count()) } else { value };
                self.draw_text_widget(id, Look::Text(&text))
            }
            FieldKind::Choice { options, .. } => {
                let index = self.field_options(id).iter().position(|o| o.0 == value);
                if self.field_flags(id) & COMBO != 0 {
                    let label = index.and_then(|i| options.get(i)).cloned().unwrap_or(value);
                    self.draw_text_widget(id, Look::Text(&label))
                } else {
                    self.draw_text_widget(id, Look::List(&options, index))
                }
            }
            _ => Ok(vec![]),
        }
    }

    fn draw_text_widget(&mut self, id: ObjId, look: Look) -> Result<Vec<ObjId>> {
        let Some(d) = self.dict(id) else { return Ok(vec![]) };
        let Some((mut c, w, h, border, rotate)) = self.widget_canvas(d, false) else { return Ok(vec![]) };
        let da = self.default_appearance(id);
        let flags = self.field_flags(id);
        let align = self
            .field_attr(id, b"Q")
            .or_else(|| get(&self.doc, self.acro_form()?, b"Q"))
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0);
        let multiline = matches!(self.field_kind(id), FieldKind::Text { multiline: true, .. });
        let max_len = match self.field_kind(id) {
            FieldKind::Text { max_len: Some(n), .. } if flags & COMB != 0 && !multiline => Some(n),
            _ => None,
        };
        let pad = (2.0 * border).max(2.0);
        let (iw, ih) = ((w - 2.0 * pad).max(1.0), (h - 2.0 * border).max(1.0));
        c.raw("/Tx BMC\nq");
        c.op(&[border, border, w - 2.0 * border, h - 2.0 * border], "re");
        c.raw("W n");
        let mut set;
        match look {
            Look::Text(text) => {
                set = Typeset::new(self.form_font(&da.font, text));
                let text = set.shape(text);
                if multiline {
                    let lines_at = |size: f32| fonts::wrap(&text, size, iw);
                    let mut size = if da.size > 0.0 { da.size } else { 12.0 };
                    let mut lines = lines_at(size);
                    // Only words that cannot be broken make the text smaller.
                    let word = |g: &Glyph| matches!(g.ch, ' ' | '\n') || win_ansi(g.ch).is_none();
                    let longest = text.split(word).map(|w| fonts::width(w, 1.0)).fold(0.0, f32::max);
                    let too_big = |size: f32, lines: usize| {
                        lines as f32 * size * LEADING > ih - 2.0 || longest * size > iw
                    };
                    while da.size == 0.0 && size > 4.0 && too_big(size, lines.len()) {
                        size -= 0.5;
                        lines = lines_at(size);
                    }
                    c.raw("BT");
                    c.fill_color(da.color);
                    c.font(&set.base, size);
                    for (i, line) in lines.iter().enumerate() {
                        let y = h - pad - size * (0.8 + i as f32 * LEADING);
                        set.draw(&mut c, pad + indent(align, iw - fonts::width(line, size)), y, size, line);
                    }
                    c.raw("ET");
                } else {
                    let mut size = da.size;
                    if size == 0.0 {
                        let natural = fonts::width(&text, 1.0).max(0.01);
                        let widest = if max_len.is_some() { f32::MAX } else { iw / natural };
                        size = (ih / LEADING).min(widest).clamp(4.0, 144.0);
                    }
                    // East Asian characters fill the em square, which sits lower than capitals.
                    let tall = text.iter().any(|g| win_ansi(g.ch).is_none());
                    let y = h / 2.0 - if tall { 0.37 } else { (ASCENT - DESCENT) / 2.0 } * size;
                    c.raw("BT");
                    c.fill_color(da.color);
                    c.font(&set.base, size);
                    if let Some(n) = max_len {
                        let cell = w / n as f32;
                        let skip = indent(align, n.saturating_sub(text.len()) as f32).floor();
                        for (i, g) in text.iter().enumerate() {
                            let x = cell * (i as f32 + skip) + (cell - fonts::width(&[*g], size)) / 2.0;
                            set.draw(&mut c, x, y, size, &[*g]);
                        }
                    } else {
                        // Text wider than the field starts at its left edge.
                        let x = pad + indent(align, (iw - fonts::width(&text, size)).max(0.0));
                        set.draw(&mut c, x, y, size, &text);
                    }
                    c.raw("ET");
                }
            }
            Look::List(options, selected) => {
                let size = if da.size > 0.0 { da.size } else { 12.0 };
                let line = size * LEADING;
                let rows = ((ih / line).floor() as usize).max(1);
                let top = selected.map_or(0, |s| (s + 1).saturating_sub(rows));
                let shown = &options[top..options.len().min(top + rows + 1)];
                set = Typeset::new(self.form_font(&da.font, &shown.concat()));
                for (i, text) in shown.iter().enumerate() {
                    let text = set.shape(text);
                    let y = h - border - line * (i + 1) as f32;
                    if selected == Some(top + i) {
                        c.fill_color([153, 193, 218]);
                        c.op(&[border, y, w - 2.0 * border, line], "re");
                        c.raw("f");
                    }
                    c.raw("BT");
                    c.fill_color(da.color);
                    c.font(&set.base, size);
                    set.draw(&mut c, pad + indent(align, iw - fonts::width(&text, size)), y + size * 0.27, size, &text);
                    c.raw("ET");
                }
            }
        }
        c.raw("Q\nEMC");
        set.embed(&mut self.doc, &mut c)?;
        self.set_normal_appearance(id, c.into_form(w, h, rotate))
    }

    /// Gives a check box or radio button that lacks them its on and off appearances.
    fn draw_button(&mut self, id: ObjId) -> Result<()> {
        let radio = self.field_kind(id) == FieldKind::Radio;
        let Some(d) = self.dict(id) else { return Ok(()) };
        let mk = get_dict(&self.doc, d, b"MK");
        let mark = mk.and_then(|m| get(&self.doc, m, b"CA")?.as_str().ok()?.first().copied());
        let mark = mark.unwrap_or(if radio { b'l' } else { b'4' });
        let round = radio && mark == b'l';
        let Some((off, w, h, _, rotate)) = self.widget_canvas(d, round) else {
            bail!("the button has no size")
        };
        let Some((mut on, ..)) = self.widget_canvas(d, round) else { bail!("the button has no size") };
        let da = self.default_appearance(id);
        let font = Font::dingbats();
        let size = if da.size > 0.0 { da.size } else { w.min(h) * if round { 0.6 } else { 0.8 } };
        on.raw("q\nBT");
        on.fill_color(da.color);
        on.font(&font, size);
        on.op(&[(w - font.widths[mark as usize] * size / 1000.0) / 2.0, h / 2.0 - 0.35 * size], "Td");
        on.show(&[mark]);
        on.raw("ET\nQ");

        // Radio buttons need distinct names to tell which one is selected.
        let value = self.field_attr(id, b"V").and_then(|v| v.as_name().ok()).filter(|_| !radio);
        let current = get_name(&self.doc, d, b"AS").or(value).filter(|s| *s != b"Off").map(<[u8]>::to_vec);
        let name = current.unwrap_or_else(|| if radio { format!("Choice{}", id.0).into_bytes() } else { b"Yes".to_vec() });
        let mut n = Dictionary::new();
        n.set(name, add_object(&mut self.doc, on.into_form(w, h, rotate))?);
        n.set("Off", add_object(&mut self.doc, off.into_form(w, h, rotate))?);
        let mut ap = Dictionary::new();
        ap.set("N", n);
        dict_mut(&mut self.doc, id)?.set("AP", ap);
        Ok(())
    }
}

fn indent(align: i64, free: f32) -> f32 {
    match align {
        1 => free / 2.0,
        2 => free,
        _ => 0.0,
    }
}
