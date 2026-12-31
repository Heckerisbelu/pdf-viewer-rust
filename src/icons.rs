//! Toolbar icons drawn as vectors, so they need no icon font and stay sharp.

use eframe::egui::{self, Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Select, Hand, Highlight, Underline, Strike, Note, EditText, Text, Draw, Rectangle, Ellipse, Line, Arrow, Image, Sign,
    Undo, Redo, ZoomIn, ZoomOut, FitWidth, FitPage, Prev, Next,
    Pages, Bookmarks, Comments, Search,
    RotateLeft, RotateRight, Delete, AddPage, InsertFile, Extract, Close, Edit, Print,
}

/// Paints into a 20 x 20 design grid scaled to `rect`.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width() / 20.0;
    let at = |x: f32, y: f32| rect.min + vec2(x, y) * s;
    let st = Stroke::new(1.5 * s, color);
    let line = |pts: &[(f32, f32)]| {
        p.add(Shape::line(pts.iter().map(|q| at(q.0, q.1)).collect(), st));
    };
    let fill = |pts: &[(f32, f32)]| {
        p.add(Shape::convex_polygon(pts.iter().map(|q| at(q.0, q.1)).collect(), color, Stroke::NONE));
    };
    let boxed = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        p.rect_stroke(Rect::from_min_max(at(x0, y0), at(x1, y1)), r * s, st, StrokeKind::Middle);
    };
    let arc = |cx: f32, cy: f32, r: f32, a0: f32, a1: f32| {
        let pts: Vec<Pos2> = (0..=20)
            .map(|i| {
                let a = (a0 + (a1 - a0) * i as f32 / 20.0).to_radians();
                at(cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        p.add(Shape::line(pts, st));
    };
    match icon {
        Icon::Select => {
            line(&[(5.0, 3.0), (5.0, 16.0), (8.4, 12.8), (10.8, 17.4), (12.8, 16.4), (10.5, 12.0), (15.0, 11.8), (5.0, 3.0)]);
        }
        Icon::Hand => {
            line(&[(6.0, 11.5), (6.0, 6.0)]);
            line(&[(8.7, 10.0), (8.7, 4.0)]);
            line(&[(11.4, 10.0), (11.4, 4.0)]);
            line(&[(14.1, 11.0), (14.1, 5.8)]);
            line(&[(6.0, 11.5), (3.6, 9.6), (3.0, 10.8), (7.0, 16.8), (12.8, 16.8), (14.1, 14.0), (14.1, 10.0)]);
        }
        Icon::Highlight => {
            line(&[(7.0, 10.5), (13.0, 3.5), (16.0, 6.2), (10.0, 13.0), (7.0, 10.5)]);
            line(&[(7.0, 10.5), (6.0, 14.0), (10.0, 13.0)]);
            p.rect_filled(Rect::from_min_max(at(3.0, 15.5), at(17.0, 18.0)), 1.0, Color32::from_rgb(250, 204, 21));
        }
        Icon::Underline => {
            line(&[(6.0, 3.0), (6.0, 9.0), (7.2, 11.6), (10.0, 12.8), (12.8, 11.6), (14.0, 9.0), (14.0, 3.0)]);
            line(&[(4.5, 16.5), (15.5, 16.5)]);
        }
        Icon::Strike => {
            line(&[(14.0, 5.2), (12.5, 3.6), (10.0, 3.0), (7.2, 3.8), (6.3, 6.0), (7.4, 8.2), (10.0, 9.8)]);
            line(&[(10.0, 9.8), (13.0, 11.6), (13.8, 13.8), (12.6, 16.0), (10.0, 16.8), (7.4, 16.2), (6.0, 14.4)]);
            line(&[(3.5, 9.9), (16.5, 9.9)]);
        }
        Icon::Note => {
            line(&[(3.0, 4.0), (17.0, 4.0), (17.0, 13.5), (10.0, 13.5), (6.5, 17.0), (6.5, 13.5), (3.0, 13.5), (3.0, 4.0)]);
            line(&[(6.0, 7.3), (14.0, 7.3)]);
            line(&[(6.0, 10.2), (11.5, 10.2)]);
        }
        Icon::EditText => {
            line(&[(3.0, 14.5), (6.5, 5.0), (10.0, 14.5)]);
            line(&[(4.3, 11.2), (8.7, 11.2)]);
            line(&[(12.2, 3.0), (14.2, 4.0), (16.2, 3.0)]);
            line(&[(14.2, 4.0), (14.2, 16.0)]);
            line(&[(12.2, 17.0), (14.2, 16.0), (16.2, 17.0)]);
        }
        Icon::Text => {
            line(&[(4.5, 6.5), (4.5, 4.0), (15.5, 4.0), (15.5, 6.5)]);
            line(&[(10.0, 4.0), (10.0, 16.0)]);
            line(&[(7.8, 16.0), (12.2, 16.0)]);
        }
        Icon::Draw => {
            line(&[(4.0, 16.0), (5.0, 12.2), (13.2, 4.0), (16.0, 6.8), (7.8, 15.0), (4.0, 16.0)]);
            line(&[(11.4, 5.8), (14.2, 8.6)]);
        }
        Icon::Edit => {
            line(&[(4.0, 16.0), (5.0, 12.2), (13.2, 4.0), (16.0, 6.8), (7.8, 15.0), (4.0, 16.0)]);
        }
        Icon::Rectangle => boxed(3.0, 5.0, 17.0, 15.0, 1.0),
        Icon::Ellipse => {
            p.add(Shape::ellipse_stroke(at(10.0, 10.0), vec2(7.2, 5.6) * s, st));
        }
        Icon::Line => line(&[(4.0, 16.0), (16.0, 4.0)]),
        Icon::Arrow => {
            line(&[(4.0, 16.0), (16.0, 4.0)]);
            line(&[(9.5, 4.0), (16.0, 4.0), (16.0, 10.5)]);
        }
        Icon::Image => {
            boxed(3.0, 4.0, 17.0, 16.0, 1.5);
            p.circle_filled(at(7.2, 8.0), 1.4 * s, color);
            line(&[(3.5, 14.5), (8.0, 10.8), (10.5, 13.0), (13.0, 9.5), (16.7, 13.5)]);
        }
        Icon::Sign => {
            line(&[(3.0, 12.5), (5.5, 6.0), (7.4, 3.8), (8.0, 6.0), (6.0, 12.6), (8.6, 9.2), (9.6, 9.6), (9.4, 12.4), (11.6, 9.6), (12.4, 12.0), (14.0, 10.6), (17.0, 11.0)]);
            line(&[(3.0, 16.5), (17.0, 16.5)]);
        }
        Icon::Undo => {
            arc(10.5, 11.5, 5.0, 190.0, 400.0);
            fill(&[(2.8, 9.8), (8.6, 9.0), (4.6, 14.4)]);
        }
        Icon::Redo => {
            arc(9.5, 11.5, 5.0, 140.0, 350.0);
            fill(&[(17.2, 9.8), (11.4, 9.0), (15.4, 14.4)]);
        }
        Icon::ZoomIn | Icon::ZoomOut => {
            line(&[(5.0, 10.0), (15.0, 10.0)]);
            if icon == Icon::ZoomIn {
                line(&[(10.0, 5.0), (10.0, 15.0)]);
            }
        }
        Icon::FitWidth => {
            line(&[(3.0, 4.0), (3.0, 16.0)]);
            line(&[(17.0, 4.0), (17.0, 16.0)]);
            line(&[(5.5, 10.0), (14.5, 10.0)]);
            line(&[(7.8, 7.6), (5.4, 10.0), (7.8, 12.4)]);
            line(&[(12.2, 7.6), (14.6, 10.0), (12.2, 12.4)]);
        }
        Icon::FitPage => {
            boxed(6.0, 5.0, 14.0, 15.0, 0.5);
            for (x, y, dx, dy) in [(3.0, 2.0, 1.0, 1.0), (17.0, 2.0, -1.0, 1.0), (3.0, 18.0, 1.0, -1.0), (17.0, 18.0, -1.0, -1.0)] {
                line(&[(x + 3.0 * dx, y), (x, y), (x, y + 3.0 * dy)]);
            }
        }
        Icon::Prev => line(&[(5.0, 12.5), (10.0, 7.5), (15.0, 12.5)]),
        Icon::Next => line(&[(5.0, 7.5), (10.0, 12.5), (15.0, 7.5)]),
        Icon::Pages => {
            boxed(6.5, 6.0, 16.0, 17.0, 1.0);
            line(&[(4.0, 14.0), (4.0, 3.5), (13.0, 3.5)]);
        }
        Icon::Bookmarks => line(&[(5.5, 3.0), (14.5, 3.0), (14.5, 17.0), (10.0, 13.0), (5.5, 17.0), (5.5, 3.0)]),
        Icon::Comments => {
            line(&[(3.0, 4.0), (17.0, 4.0), (17.0, 13.5), (10.0, 13.5), (6.5, 17.0), (6.5, 13.5), (3.0, 13.5), (3.0, 4.0)]);
        }
        Icon::Search => {
            p.circle_stroke(at(8.7, 8.7), 5.0 * s, st);
            line(&[(12.4, 12.4), (17.0, 17.0)]);
        }
        Icon::RotateLeft => {
            arc(10.0, 10.5, 5.6, -60.0, 200.0);
            fill(&[(9.2, 1.6), (9.2, 8.4), (4.6, 5.0)]);
        }
        Icon::RotateRight => {
            arc(10.0, 10.5, 5.6, -20.0, 240.0);
            fill(&[(10.8, 1.6), (10.8, 8.4), (15.4, 5.0)]);
        }
        Icon::Delete => {
            line(&[(3.5, 5.5), (16.5, 5.5)]);
            line(&[(8.0, 5.5), (8.0, 3.2), (12.0, 3.2), (12.0, 5.5)]);
            line(&[(5.2, 5.5), (6.0, 17.0), (14.0, 17.0), (14.8, 5.5)]);
            line(&[(8.4, 8.5), (8.6, 14.2)]);
            line(&[(11.6, 8.5), (11.4, 14.2)]);
        }
        Icon::AddPage => {
            line(&[(10.0, 17.0), (4.5, 17.0), (4.5, 3.0), (11.5, 3.0), (15.0, 6.5), (15.0, 9.5)]);
            line(&[(14.0, 11.5), (14.0, 17.5)]);
            line(&[(11.0, 14.5), (17.0, 14.5)]);
        }
        Icon::InsertFile => {
            line(&[(11.0, 17.0), (15.5, 17.0), (15.5, 6.5), (12.0, 3.0), (5.5, 3.0), (5.5, 7.0)]);
            line(&[(2.5, 12.0), (10.5, 12.0)]);
            line(&[(7.6, 9.0), (10.6, 12.0), (7.6, 15.0)]);
        }
        Icon::Extract => {
            line(&[(8.0, 3.0), (4.5, 3.0), (4.5, 17.0), (14.0, 17.0), (14.0, 14.5)]);
            line(&[(8.5, 9.5), (16.5, 9.5)]);
            line(&[(13.6, 6.5), (16.6, 9.5), (13.6, 12.5)]);
        }
        Icon::Print => {
            line(&[(6.0, 7.0), (6.0, 3.0), (14.0, 3.0), (14.0, 7.0)]);
            line(&[(6.0, 14.0), (3.0, 14.0), (3.0, 7.0), (17.0, 7.0), (17.0, 14.0), (14.0, 14.0)]);
            boxed(6.0, 11.5, 14.0, 17.0, 0.0);
        }
        Icon::Close => {
            line(&[(5.5, 5.5), (14.5, 14.5)]);
            line(&[(14.5, 5.5), (5.5, 14.5)]);
        }
    }
}

/// A square icon button with a tooltip that is also its accessible name.
pub fn button(ui: &mut Ui, icon: Icon, tip: &str, selected: bool, enabled: bool) -> Response {
    sized_button(ui, icon, tip, selected, enabled, 30.0)
}

pub fn sized_button(ui: &mut Ui, icon: Icon, tip: &str, selected: bool, enabled: bool, size: f32) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), sense);
    let v = ui.visuals();
    if selected {
        ui.painter().rect_filled(rect, 5.0, v.selection.bg_fill);
    } else if enabled && (resp.hovered() || resp.has_focus()) {
        ui.painter().rect_filled(rect, 5.0, v.widgets.hovered.weak_bg_fill);
    }
    let color = if !enabled {
        v.weak_text_color().gamma_multiply(0.5)
    } else if selected {
        v.selection.stroke.color
    } else {
        v.widgets.inactive.fg_stroke.color
    };
    let side = (size * 0.62).round();
    paint(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(side)), icon, color);
    let label = tip.to_owned();
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, &label));
    resp.on_hover_text(tip)
}
