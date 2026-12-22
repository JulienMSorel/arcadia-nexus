//! The line icons of the mockups (24 x 24 viewBox, round caps), as plain
//! geometry, and the app icon rasterized to RGBA for the window and the
//! tray. Pure: no egui, no Windows.

/// One stroked shape in the 24 x 24 icon box.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Circle {
        c: (f32, f32),
        r: f32,
    },
    /// Open polyline.
    Line(Vec<(f32, f32)>),
    /// Closed polyline.
    Closed(Vec<(f32, f32)>),
    RoundRect {
        min: (f32, f32),
        size: (f32, f32),
        r: f32,
    },
}

/// Which icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// The app's mark: a node joined to three others.
    Nexus,
    Monitor,
    Minecraft,
    Folder,
    Screen,
    UserPlus,
    Gear,
    /// The `+` of the "New" button (Invites).
    Plus,
    /// Two sheets: "Copy code".
    Copy,
    /// An isometric block: the guest's "Servidor de Minecraft" card.
    Cube,
    /// A padlock: the guest's "only this port" note, a read-only share.
    Lock,
    /// A pencil: a share other devices may change.
    Pencil,
    /// Uploads.
    ArrowUp,
    /// Downloads.
    ArrowDown,
    /// "New folder".
    FolderPlus,
    /// A file, one with a play mark, and one with lines.
    File,
    FileVideo,
    FileText,
    /// Finished well; a ticked box.
    Check,
    /// Something went wrong or waits for an answer.
    Alert,
}

impl Icon {
    /// Stroke width in viewBox units.
    pub fn stroke(self) -> f32 {
        match self {
            Icon::Nexus | Icon::Plus | Icon::ArrowUp | Icon::ArrowDown => 2.0,
            Icon::Check => 2.2,
            Icon::File | Icon::FileVideo | Icon::FileText => 1.6,
            _ => 1.8,
        }
    }

    pub fn shapes(self) -> Vec<Shape> {
        use Shape::*;
        let line = |pts: &[(f32, f32)]| Line(pts.to_vec());
        match self {
            Icon::Nexus => vec![
                Circle {
                    c: (12.0, 12.0),
                    r: 3.0,
                },
                Circle {
                    c: (4.0, 6.0),
                    r: 2.0,
                },
                Circle {
                    c: (20.0, 6.0),
                    r: 2.0,
                },
                Circle {
                    c: (12.0, 21.0),
                    r: 2.0,
                },
                line(&[(6.0, 7.0), (10.0, 10.5)]),
                line(&[(18.0, 7.0), (14.0, 10.5)]),
                line(&[(12.0, 15.0), (12.0, 19.0)]),
            ],
            Icon::Monitor => vec![
                RoundRect {
                    min: (3.0, 4.0),
                    size: (18.0, 12.0),
                    r: 2.0,
                },
                line(&[(8.0, 20.0), (16.0, 20.0)]),
                line(&[(12.0, 16.0), (12.0, 20.0)]),
            ],
            Icon::Minecraft => vec![
                RoundRect {
                    min: (4.0, 4.0),
                    size: (16.0, 16.0),
                    r: 1.0,
                },
                RoundRect {
                    min: (8.0, 9.0),
                    size: (3.0, 3.0),
                    r: 0.0,
                },
                RoundRect {
                    min: (13.0, 9.0),
                    size: (3.0, 3.0),
                    r: 0.0,
                },
                RoundRect {
                    min: (10.0, 12.0),
                    size: (4.0, 4.0),
                    r: 0.0,
                },
            ],
            Icon::Folder => vec![Closed(vec![
                (3.0, 7.0),
                (3.6, 5.6),
                (5.0, 5.0),
                (9.0, 5.0),
                (11.0, 7.0),
                (19.0, 7.0),
                (20.4, 7.6),
                (21.0, 9.0),
                (21.0, 17.0),
                (20.4, 18.4),
                (19.0, 19.0),
                (5.0, 19.0),
                (3.6, 18.4),
                (3.0, 17.0),
            ])],
            Icon::Screen => vec![
                RoundRect {
                    min: (3.0, 4.0),
                    size: (18.0, 12.0),
                    r: 2.0,
                },
                Closed(vec![(10.0, 9.0), (14.0, 11.0), (10.0, 13.0)]),
            ],
            Icon::UserPlus => vec![
                Circle {
                    c: (9.0, 7.0),
                    r: 4.0,
                },
                line(&[
                    (16.0, 21.0),
                    (16.0, 19.0),
                    (14.8, 16.2),
                    (12.0, 15.0),
                    (6.0, 15.0),
                    (3.2, 16.2),
                    (2.0, 19.0),
                    (2.0, 21.0),
                ]),
                line(&[(19.0, 8.0), (19.0, 14.0)]),
                line(&[(22.0, 11.0), (16.0, 11.0)]),
            ],
            Icon::Gear => vec![
                Circle {
                    c: (12.0, 12.0),
                    r: 3.0,
                },
                Closed(gear_outline()),
            ],
            Icon::Plus => vec![
                line(&[(12.0, 5.0), (12.0, 19.0)]),
                line(&[(5.0, 12.0), (19.0, 12.0)]),
            ],
            Icon::Copy => vec![
                RoundRect {
                    min: (9.0, 9.0),
                    size: (12.0, 12.0),
                    r: 2.0,
                },
                line(&[(5.0, 15.0), (5.0, 5.0), (5.6, 3.6), (7.0, 3.0), (17.0, 3.0)]),
            ],
            Icon::Cube => vec![
                Closed(vec![
                    (12.0, 2.0),
                    (21.0, 7.0),
                    (21.0, 17.0),
                    (12.0, 22.0),
                    (3.0, 17.0),
                    (3.0, 7.0),
                ]),
                line(&[(3.0, 7.0), (12.0, 12.0), (21.0, 7.0)]),
                line(&[(12.0, 12.0), (12.0, 22.0)]),
            ],
            Icon::Lock => vec![
                RoundRect {
                    min: (5.0, 11.0),
                    size: (14.0, 10.0),
                    r: 2.0,
                },
                Line(lock_shackle()),
            ],
            Icon::Pencil => vec![
                line(&[(12.0, 20.0), (21.0, 20.0)]),
                Closed(vec![
                    (16.5, 3.5),
                    (18.0, 2.9),
                    (19.5, 3.5),
                    (20.1, 5.0),
                    (19.5, 6.5),
                    (7.0, 19.0),
                    (3.0, 20.0),
                    (4.0, 16.0),
                ]),
            ],
            Icon::ArrowUp => vec![
                line(&[(12.0, 19.0), (12.0, 5.0)]),
                line(&[(6.0, 11.0), (12.0, 5.0), (18.0, 11.0)]),
            ],
            Icon::ArrowDown => vec![
                line(&[(12.0, 5.0), (12.0, 19.0)]),
                line(&[(5.0, 12.0), (12.0, 19.0), (19.0, 12.0)]),
            ],
            Icon::FolderPlus => {
                let mut shapes = Icon::Folder.shapes();
                shapes.push(line(&[(12.0, 10.5), (12.0, 15.5)]));
                shapes.push(line(&[(9.5, 13.0), (14.5, 13.0)]));
                shapes
            }
            Icon::File => vec![
                Closed(vec![
                    (14.0, 3.0),
                    (6.0, 3.0),
                    (4.6, 3.6),
                    (4.0, 5.0),
                    (4.0, 19.0),
                    (4.6, 20.4),
                    (6.0, 21.0),
                    (18.0, 21.0),
                    (19.4, 20.4),
                    (20.0, 19.0),
                    (20.0, 9.0),
                ]),
                line(&[(14.0, 3.0), (14.0, 9.0), (20.0, 9.0)]),
            ],
            Icon::FileVideo => {
                let mut shapes = Icon::File.shapes();
                shapes.push(Closed(vec![(10.0, 12.0), (15.0, 15.0), (10.0, 18.0)]));
                shapes
            }
            Icon::FileText => {
                let mut shapes = Icon::File.shapes();
                shapes.push(line(&[(8.0, 13.0), (16.0, 13.0)]));
                shapes.push(line(&[(8.0, 17.0), (13.0, 17.0)]));
                shapes
            }
            Icon::Check => vec![line(&[(5.0, 12.0), (10.0, 17.0), (19.0, 7.0)])],
            Icon::Alert => vec![
                Circle {
                    c: (12.0, 12.0),
                    r: 9.0,
                },
                line(&[(12.0, 7.5), (12.0, 13.0)]),
                line(&[(12.0, 16.0), (12.0, 16.6)]),
            ],
        }
    }
}

/// The padlock's shackle: up from (8, 11), a half circle of radius 4
/// around (12, 7), down to (16, 11).
fn lock_shackle() -> Vec<(f32, f32)> {
    let mut pts = vec![(8.0, 11.0)];
    for k in 0..=12 {
        let a = std::f32::consts::PI * (1.0 + k as f32 / 12.0);
        pts.push((12.0 + 4.0 * a.cos(), 7.0 + 4.0 * a.sin()));
    }
    pts.push((16.0, 11.0));
    pts
}

/// An eight-tooth gear around (12, 12).
fn gear_outline() -> Vec<(f32, f32)> {
    let mut pts = Vec::new();
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::TAU / 8.0;
        for (da, r) in [(-0.30, 7.4), (-0.17, 9.8), (0.17, 9.8), (0.30, 7.4)] {
            let ang = a + da;
            pts.push((12.0 + r * ang.cos(), 12.0 + r * ang.sin()));
        }
    }
    pts
}

fn dist_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (abx, aby) = (b.0 - a.0, b.1 - a.1);
    let (apx, apy) = (p.0 - a.0, p.1 - a.1);
    let len2 = abx * abx + aby * aby;
    let t = if len2 == 0.0 {
        0.0
    } else {
        ((apx * abx + apy * aby) / len2).clamp(0.0, 1.0)
    };
    let (dx, dy) = (apx - t * abx, apy - t * aby);
    (dx * dx + dy * dy).sqrt()
}

/// Distance from `p` to the outline of `shape` (viewBox units).
fn distance(shape: &Shape, p: (f32, f32)) -> f32 {
    let polyline = |pts: &[(f32, f32)], closed: bool| {
        let mut d = f32::MAX;
        for w in pts.windows(2) {
            d = d.min(dist_to_segment(p, w[0], w[1]));
        }
        if closed && pts.len() > 2 {
            d = d.min(dist_to_segment(p, pts[pts.len() - 1], pts[0]));
        }
        d
    };
    match shape {
        Shape::Circle { c, r } => (((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)).sqrt() - r).abs(),
        Shape::Line(pts) => polyline(pts, false),
        Shape::Closed(pts) => polyline(pts, true),
        Shape::RoundRect { min, size, .. } => {
            let (x0, y0, x1, y1) = (min.0, min.1, min.0 + size.0, min.1 + size.1);
            polyline(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)], true)
        }
    }
}

/// `icon` as straight RGBA pixels, `size` x `size`, in colour `rgb` on a
/// transparent background (anti-aliased by distance to the strokes).
/// `stroke_scale` thickens the lines for small sizes such as the tray.
pub fn rgba(icon: Icon, size: u32, rgb: (u8, u8, u8), stroke_scale: f32) -> Vec<u8> {
    let shapes = icon.shapes();
    let unit = 24.0 / size as f32;
    let half = icon.stroke() * stroke_scale / 2.0;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            // Pixel centre in viewBox units.
            let p = ((x as f32 + 0.5) * unit, (y as f32 + 0.5) * unit);
            let d = shapes
                .iter()
                .map(|s| distance(s, p))
                .fold(f32::MAX, f32::min);
            let coverage = ((half - d) / unit + 0.5).clamp(0.0, 1.0);
            out.extend_from_slice(&[rgb.0, rgb.1, rgb.2, (coverage * 255.0).round() as u8]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(px: &[u8], size: u32, x: u32, y: u32) -> u8 {
        px[((y * size + x) * 4 + 3) as usize]
    }

    #[test]
    fn app_icon_draws_the_rings_and_leaves_their_centres_empty() {
        let size = 48;
        let px = rgba(Icon::Nexus, size, (0xe2, 0xb3, 0x3c), 1.0);
        assert_eq!(px.len(), (size * size * 4) as usize);
        // Centre of the middle ring (12, 12) is empty; the ring at radius 3
        // (x = 15 -> pixel 30) is drawn.
        assert_eq!(alpha(&px, size, 24, 24), 0);
        assert_eq!(alpha(&px, size, 30, 24), 255);
        // A corner is empty.
        assert_eq!(alpha(&px, size, 0, 47), 0);
        // Colour is the one asked for.
        assert_eq!(
            &px[(24 * size + 30) as usize * 4..][..3],
            &[0xe2, 0xb3, 0x3c]
        );
    }

    #[test]
    fn every_icon_has_shapes_inside_the_box() {
        for icon in [
            Icon::Nexus,
            Icon::Monitor,
            Icon::Minecraft,
            Icon::Folder,
            Icon::Screen,
            Icon::UserPlus,
            Icon::Gear,
            Icon::Plus,
            Icon::Copy,
            Icon::Cube,
            Icon::Lock,
            Icon::Pencil,
            Icon::ArrowUp,
            Icon::ArrowDown,
            Icon::FolderPlus,
            Icon::File,
            Icon::FileVideo,
            Icon::FileText,
            Icon::Check,
            Icon::Alert,
        ] {
            let shapes = icon.shapes();
            assert!(!shapes.is_empty());
            let px = rgba(icon, 24, (255, 255, 255), 1.0);
            let drawn = px.chunks(4).filter(|p| p[3] > 128).count();
            assert!(drawn > 20, "{icon:?} draws {drawn} pixels");
        }
    }
}
