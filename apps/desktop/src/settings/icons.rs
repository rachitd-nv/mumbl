//! Small stroke icons share a 16 point grid with the row title.
use eframe::egui::{self, Color32, Painter, Pos2, Rect, Stroke, StrokeKind, vec2};

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Wave,
    Mic,
    Text,
    Sparkle,
    History,
    Pulse,
    Keyboard,
    Tap,
    Language,
    Clock,
    Chevron,
    Down,
    More,
    Back,
    Quit,
    Search,
    Copy,
    Copied,
    ExitFullscreen,
    Close,
}

pub(super) fn draw(painter: &Painter, center: Pos2, icon: Icon, color: Color32) {
    let stroke = Stroke::new(1.4, color);
    let p = |x: f32, y: f32| center + vec2(x, y);
    let path = |points: &[(i8, i8)]| {
        painter.add(egui::Shape::line(
            points.iter().map(|&(x, y)| p(x as f32, y as f32)).collect(),
            stroke,
        ))
    };
    let rect = |w: f32, h: f32, r: u8, y: f32| {
        painter.rect_stroke(
            Rect::from_center_size(p(0., y), vec2(w, h)),
            r,
            stroke,
            StrokeKind::Middle,
        )
    };
    let ring = |radius: f32| painter.circle_stroke(center, radius, stroke);
    match icon {
        Icon::Wave => {
            for (x, h) in [(-6, 1), (-3, 4), (0, 7), (3, 3), (6, 1)] {
                path(&[(x, -h), (x, h)]);
            }
        }
        Icon::Mic => {
            rect(5., 9., 3, -2.5);
            path(&[
                (-5, -2),
                (-5, 0),
                (-4, 2),
                (-2, 4),
                (2, 4),
                (4, 2),
                (5, 0),
                (5, -2),
            ]);
            path(&[(0, 4), (0, 7)]);
        }
        Icon::Text => {
            for (y, x) in [(-5, 6), (0, 6), (5, 2)] {
                path(&[(-6, y), (x, y)]);
            }
        }
        Icon::Sparkle => {
            path(&[
                (-1, -6),
                (1, -1),
                (6, 1),
                (1, 3),
                (-1, 7),
                (-3, 3),
                (-7, 1),
                (-3, -1),
                (-1, -6),
            ]);
            path(&[(5, -7), (5, -3)]);
            path(&[(3, -5), (7, -5)]);
        }
        Icon::Clock | Icon::History => {
            if matches!(icon, Icon::History) {
                painter.add(egui::Shape::line(
                    (0..=26)
                        .map(|i| {
                            let a = 3.55 + i as f32 * 0.205;
                            p(6.3 * a.cos(), 6.3 * a.sin())
                        })
                        .collect(),
                    stroke,
                ));
                path(&[(-7, -6), (-7, -2), (-3, -2)]);
            } else {
                ring(6.25);
            }
            path(&[(0, -4), (0, 0), (3, 2)]);
        }
        Icon::Pulse => {
            path(&[(-8, 0), (-4, 0), (-2, -6), (2, 6), (4, 0), (8, 0)]);
        }
        Icon::Keyboard => {
            rect(14., 10., 2, 0.);
            for y in [-2, 0] {
                for x in [-4, -1, 2, 4] {
                    painter.circle_filled(p(x as f32, y as f32), 0.75, color);
                }
            }
            path(&[(-3, 2), (3, 2)]);
        }
        Icon::Tap => {
            path(&[
                (-6, 1),
                (-5, 0),
                (-2, 2),
                (-2, -5),
                (-1, -6),
                (0, -5),
                (0, -1),
                (5, 0),
                (6, 2),
                (5, 6),
                (-2, 6),
                (-6, 1),
            ]);
            path(&[(-6, -4), (-4, -3)]);
            path(&[(3, -4), (5, -5)]);
        }
        Icon::Language => {
            path(&[(-7, -4), (2, -4)]);
            path(&[(-3, -7), (-3, -4)]);
            path(&[(0, -4), (-2, 0), (-6, 4)]);
            path(&[(-5, -2), (-1, 2)]);
            path(&[(0, 7), (4, -2), (7, 7)]);
            path(&[(2, 4), (6, 4)]);
        }
        Icon::Chevron => {
            path(&[(-2, -4), (2, 0), (-2, 4)]);
        }
        Icon::Down => {
            path(&[(-4, -2), (0, 2), (4, -2)]);
        }
        Icon::Back => {
            path(&[(2, -5), (-3, 0), (2, 5)]);
        }
        Icon::More => {
            for x in [-5., 0., 5.] {
                painter.circle_filled(p(x, 0.), 1.35, color);
            }
        }
        Icon::Quit => {
            painter.add(egui::Shape::line(
                (0..=24)
                    .map(|i| {
                        let a = -0.95 + i as f32 * 0.21;
                        p(6. * a.cos(), 6. * a.sin() + 0.5)
                    })
                    .collect(),
                stroke,
            ));
            path(&[(0, -7), (0, 0)]);
        }
        Icon::Search => {
            painter.circle_stroke(p(-1.5, -1.5), 4.8, stroke);
            path(&[(2, 2), (6, 6)]);
        }
        Icon::Copy => {
            path(&[
                (-5, 3),
                (-6, 3),
                (-7, 2),
                (-7, -5),
                (-6, -6),
                (-5, -7),
                (2, -7),
                (3, -6),
                (3, -5),
            ]);
            painter.rect_stroke(
                Rect::from_min_max(p(-3., -3.), p(6.5, 6.5)),
                2,
                stroke,
                StrokeKind::Middle,
            );
        }
        Icon::Copied => {
            path(&[(-6, 0), (-2, 4), (6, -5)]);
        }
        Icon::ExitFullscreen => {
            for x in [-1, 1] {
                for y in [-1, 1] {
                    path(&[(7 * x, 3 * y), (3 * x, 3 * y), (3 * x, 7 * y)]);
                }
            }
        }
        Icon::Close => {
            path(&[(-4, -4), (4, 4)]);
            path(&[(-4, 4), (4, -4)]);
        }
    }
}
