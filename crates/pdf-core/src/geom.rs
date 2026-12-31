//! Page geometry. Everything outside this module uses *view space*: PDF points,
//! origin at the top-left of the page as displayed (cropped and rotated), y down.

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

impl Pt {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Normalised rectangle: x0 <= x1 and y0 <= y1.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub fn from_points(a: Pt, b: Pt) -> Self {
        Self { x0: a.x.min(b.x), y0: a.y.min(b.y), x1: a.x.max(b.x), y1: a.y.max(b.y) }
    }
    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }
    pub fn contains(&self, p: Pt) -> bool {
        p.x >= self.x0 && p.x <= self.x1 && p.y >= self.y0 && p.y <= self.y1
    }
    pub fn union(&self, o: &Rect) -> Rect {
        Rect { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }
    pub fn expand(&self, d: f32) -> Rect {
        Rect { x0: self.x0 - d, y0: self.y0 - d, x1: self.x1 + d, y1: self.y1 + d }
    }
    pub fn translate(&self, dx: f32, dy: f32) -> Rect {
        Rect { x0: self.x0 + dx, y0: self.y0 + dy, x1: self.x1 + dx, y1: self.y1 + dy }
    }
}

/// Crop box in PDF user space plus clockwise display rotation (0, 90, 180, 270).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageGeom {
    pub left: f32,
    pub bottom: f32,
    pub right: f32,
    pub top: f32,
    pub rotate: u16,
}

impl PageGeom {
    /// Width and height as displayed.
    pub fn view_size(&self) -> (f32, f32) {
        let (w, h) = (self.right - self.left, self.top - self.bottom);
        if self.rotate % 180 == 90 { (h, w) } else { (w, h) }
    }

    pub fn to_view(&self, x: f32, y: f32) -> Pt {
        match self.rotate {
            90 => Pt::new(y - self.bottom, x - self.left),
            180 => Pt::new(self.right - x, y - self.bottom),
            270 => Pt::new(self.top - y, self.right - x),
            _ => Pt::new(x - self.left, self.top - y),
        }
    }

    pub fn to_pdf(&self, p: Pt) -> (f32, f32) {
        match self.rotate {
            90 => (p.y + self.left, p.x + self.bottom),
            180 => (self.right - p.x, p.y + self.bottom),
            270 => (self.right - p.y, self.top - p.x),
            _ => (p.x + self.left, self.top - p.y),
        }
    }

    pub fn rect_to_view(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect::from_points(self.to_view(x0, y0), self.to_view(x1, y1))
    }

    /// Returns [left, bottom, right, top] in PDF user space.
    pub fn rect_to_pdf(&self, r: Rect) -> [f32; 4] {
        let a = self.to_pdf(Pt::new(r.x0, r.y0));
        let b = self.to_pdf(Pt::new(r.x1, r.y1));
        [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_and_pdf_round_trip_for_every_rotation() {
        for rotate in [0, 90, 180, 270] {
            let g = PageGeom { left: 10.0, bottom: 20.0, right: 210.0, top: 320.0, rotate };
            let (w, h) = g.view_size();
            for p in [Pt::new(0.0, 0.0), Pt::new(w, h), Pt::new(30.0, 70.0)] {
                let (x, y) = g.to_pdf(p);
                assert!((10.0..=210.0).contains(&x) && (20.0..=320.0).contains(&y), "{rotate} {p:?}");
                assert_eq!(g.to_view(x, y), p, "rotation {rotate}");
            }
        }
        // The unrotated top-left corner is shown top-right after a 90 degree clockwise turn.
        let g = PageGeom { left: 0.0, bottom: 0.0, right: 200.0, top: 300.0, rotate: 90 };
        assert_eq!(g.to_view(0.0, 300.0), Pt::new(300.0, 0.0));
    }
}
