//! The home as a scene: an isometric house with its roof panels, battery, heat pump,
//! grid connection, charger and car. Power runs along the cables as moving light, in the
//! colour of where it comes from; the windows glow at night when the house uses power.
//!
//! Everything is projected from world coordinates (metres: x to the lower right, y to
//! the lower left, z up), so every face has the same light and every edge the same angle.

use dioxus::prelude::*;
use openhems_api::scene::VehicleView;
use openhems_api::views::Flows;
use openhems_model::AssetKind;

use crate::fmt;
use crate::text::Locale;

pub const BRAND: &str = "#1914bf";
const SOLAR: &str = "#f5a524";
const BATTERY: &str = "#3baa6e";
const GRID: &str = "#8792a5";

type P3 = (f64, f64, f64);

#[derive(Clone, Copy)]
struct Iso {
    s: f64,
    ox: f64,
    oy: f64,
}

impl Iso {
    fn p(&self, (x, y, z): P3) -> (f64, f64) {
        (
            self.ox + (x - y) * 0.866 * self.s,
            self.oy + (x + y) * 0.5 * self.s - z * self.s,
        )
    }

    fn pts(&self, ps: &[P3]) -> String {
        ps.iter()
            .map(|p| {
                let (x, y) = self.p(*p);
                format!("{x:.1},{y:.1}")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn path(&self, ps: &[P3]) -> String {
        let mut d = String::new();
        for (i, p) in ps.iter().enumerate() {
            let (x, y) = self.p(*p);
            d.push_str(&format!("{}{x:.1},{y:.1} ", if i == 0 { "M" } else { "L" }));
        }
        d
    }

    /// The three visible faces of a box: top, the face towards +y (lower left) and the
    /// face towards +x (lower right).
    fn cube(&self, (x0, y0, z0): P3, (x1, y1, z1): P3) -> [String; 3] {
        [
            self.pts(&[(x0, y0, z1), (x1, y0, z1), (x1, y1, z1), (x0, y1, z1)]),
            self.pts(&[(x0, y1, z0), (x1, y1, z0), (x1, y1, z1), (x0, y1, z1)]),
            self.pts(&[(x1, y0, z0), (x1, y1, z0), (x1, y1, z1), (x1, y0, z1)]),
        ]
    }

    /// A rectangle on the wall that faces +y (at depth `y`), from (x0, z0) to (x1, z1).
    fn on_front(&self, y: f64, x0: f64, z0: f64, x1: f64, z1: f64) -> String {
        self.pts(&[(x0, y, z0), (x1, y, z0), (x1, y, z1), (x0, y, z1)])
    }

    /// A rectangle on the wall that faces +x (at `x`), from (y0, z0) to (y1, z1).
    fn on_side(&self, x: f64, y0: f64, z0: f64, y1: f64, z1: f64) -> String {
        self.pts(&[(x, y0, z0), (x, y1, z0), (x, y1, z1), (x, y0, z1)])
    }

    /// A circle on a wall facing +x, as a polygon.
    fn disc_side(&self, x: f64, cy: f64, cz: f64, r: f64) -> String {
        let pts: Vec<P3> = (0..24)
            .map(|i| {
                let a = std::f64::consts::TAU * f64::from(i) / 24.0;
                (x, cy + r * a.cos(), cz + r * a.sin())
            })
            .collect();
        self.pts(&pts)
    }

    /// A circle on a plane facing +y, as a polygon.
    fn disc_front(&self, y: f64, cx: f64, cz: f64, r: f64) -> String {
        let pts: Vec<P3> = (0..24)
            .map(|i| {
                let a = std::f64::consts::TAU * f64::from(i) / 24.0;
                (cx + r * a.cos(), y, cz + r * a.sin())
            })
            .collect();
        self.pts(&pts)
    }
}

const W: f64 = 680.0;
const H: f64 = 470.0;
const ISO: Iso = Iso {
    s: 27.0,
    ox: 345.0,
    oy: 176.0,
};

/// How bright the scene is: 1 by day, down to 0 at night, from the sun's elevation.
pub fn daylight(elevation: f64) -> f64 {
    ((elevation + 6.0) / 12.0).clamp(0.0, 1.0)
}

fn dur(w: f64) -> String {
    let s = 3.0 - (w.abs().max(50.0).log10() - 1.7) * 0.95;
    format!("{:.2}s", s.clamp(0.5, 3.0))
}

struct Flow {
    d: String,
    color: &'static str,
    w: f64,
    /// Power runs from the end of the path back to its start.
    reverse: bool,
}

/// A chip at a point of the scene: where (in % of the picture), label and value.
#[derive(Clone, PartialEq)]
pub struct Chip {
    pub x: f64,
    pub y: f64,
    pub label: String,
    pub value: String,
    pub note: String,
    pub color: &'static str,
}

#[component]
pub fn HouseScene(flows: Flows, vehicles: Vec<VehicleView>, elevation: f64, lang: Locale) -> Element {
    let l = lang;
    let i = ISO;
    let day = daylight(elevation);
    let night = 1.0 - day;
    let f = &flows;
    let heat = f
        .devices
        .iter()
        .find(|d| matches!(d.kind, AssetKind::HeatPump | AssetKind::HeatingRod))
        .cloned();
    let car = vehicles.first().cloned();
    let car_w = car.as_ref().map_or(0.0, |v| v.charging_w);
    let car_plugged = car.as_ref().is_some_and(|v| v.connected);
    let others_w: f64 = f
        .devices
        .iter()
        .filter(|d| matches!(d.kind, AssetKind::Load | AssetKind::Appliance))
        .map(|d| d.w.max(0.0))
        .sum();
    let house_w = f.house_w + others_w;

    // ---------------- Geometry
    let ground_top = i.pts(&[
        (-2.2, -1.4, 0.0),
        (10.2, -1.4, 0.0),
        (11.2, -0.4, 0.0),
        (11.2, 9.4, 0.0),
        (10.2, 10.4, 0.0),
        (-2.2, 10.4, 0.0),
        (-3.2, 9.4, 0.0),
        (-3.2, -0.4, 0.0),
    ]);
    let t = 0.35;
    let ground_left = i.pts(&[
        (-2.2, 10.4, 0.0),
        (10.2, 10.4, 0.0),
        (10.2, 10.4, -t),
        (-2.2, 10.4, -t),
    ]);
    let ground_corner = i.pts(&[
        (10.2, 10.4, 0.0),
        (11.2, 9.4, 0.0),
        (11.2, 9.4, -t),
        (10.2, 10.4, -t),
    ]);
    let ground_right = i.pts(&[
        (11.2, -0.4, 0.0),
        (11.2, 9.4, 0.0),
        (11.2, 9.4, -t),
        (11.2, -0.4, -t),
    ]);
    let ground_left_corner = i.pts(&[
        (-3.2, 9.4, 0.0),
        (-2.2, 10.4, 0.0),
        (-2.2, 10.4, -t),
        (-3.2, 9.4, -t),
    ]);
    let drive = i.pts(&[
        (0.2, 6.5, 0.01),
        (5.6, 6.5, 0.01),
        (5.6, 10.0, 0.01),
        (0.2, 10.0, 0.01),
    ]);
    let path_stones: Vec<String> = (0..4)
        .map(|k| {
            let y = 6.7 + f64::from(k) * 0.85;
            i.pts(&[
                (6.2, y, 0.012),
                (7.0, y, 0.012),
                (7.0, y + 0.5, 0.012),
                (6.2, y + 0.5, 0.012),
            ])
        })
        .collect();
    // House body 8 × 6, walls 3.2 m.
    let wall_front = i.on_front(6.0, 0.0, 0.0, 8.0, 3.2);
    let wall_side = i.pts(&[
        (8.0, 0.0, 0.0),
        (8.0, 6.0, 0.0),
        (8.0, 6.0, 3.2),
        (8.0, 3.0, 5.2),
        (8.0, 0.0, 3.2),
    ]);
    let plinth_front = i.on_front(6.001, 0.0, 0.0, 8.0, 0.3);
    let plinth_side = i.on_side(8.001, 0.0, 0.0, 6.0, 0.3);
    let roof_back = i.pts(&[
        (-0.35, -0.45, 2.95),
        (8.35, -0.45, 2.95),
        (8.35, 3.0, 5.25),
        (-0.35, 3.0, 5.25),
    ]);
    let roof_front = i.pts(&[
        (-0.35, 3.0, 5.25),
        (8.35, 3.0, 5.25),
        (8.35, 6.45, 2.95),
        (-0.35, 6.45, 2.95),
    ]);
    let fascia_front = i.pts(&[
        (-0.35, 6.45, 2.95),
        (8.35, 6.45, 2.95),
        (8.35, 6.45, 2.78),
        (-0.35, 6.45, 2.78),
    ]);
    let fascia_side = i.pts(&[
        (8.35, -0.45, 2.95),
        (8.35, 3.0, 5.25),
        (8.35, 6.45, 2.95),
        (8.35, 6.45, 2.78),
        (8.35, 3.0, 5.08),
        (8.35, -0.45, 2.78),
    ]);
    // Panels on the front slope: u along the ridge, v down the slope.
    let roof = |u: f64, v: f64| -> P3 { (u, 3.0 + v * 3.45, 5.25 - v * 2.3 + 0.04) };
    let mut panels: Vec<String> = Vec::new();
    let cols = 6;
    for r in 0..2 {
        for c in 0..cols {
            let u0 = 0.55 + f64::from(c) * 1.2;
            let v0 = 0.12 + f64::from(r) * 0.39;
            panels.push(i.pts(&[
                roof(u0, v0),
                roof(u0 + 1.12, v0),
                roof(u0 + 1.12, v0 + 0.36),
                roof(u0, v0 + 0.36),
            ]));
        }
    }
    let panel_lines: Vec<String> = (0..2)
        .flat_map(|r| {
            (0..cols).map(move |c| {
                let u0 = 0.55 + f64::from(c) * 1.2;
                let v0 = 0.12 + f64::from(r) * 0.39;
                (u0, v0)
            })
        })
        .map(|(u0, v0)| i.path(&[roof(u0 + 0.56, v0), roof(u0 + 0.56, v0 + 0.36)]))
        .collect();
    // Windows (front at y = 6, side at x = 8) and the door.
    let win_front = [(0.8, 1.0, 2.6, 2.5), (6.8, 1.3, 7.6, 2.4)];
    let win_side = [(4.3, 1.3, 5.4, 2.4), (1.1, 1.3, 2.2, 2.4)];
    let door = i.on_front(6.003, 3.0, 0.0, 3.9, 2.2);
    let glow = (night * if house_w > 50.0 { 1.0 } else { 0.35 }).clamp(0.0, 1.0);
    // Inverter and meter on the front wall; charger next to it.
    let inv = i.cube((5.55, 5.95, 1.0), (6.35, 6.22, 1.9));
    let wallbox = i.cube((4.35, 5.95, 0.9), (4.8, 6.16, 1.6));
    // Battery against the side wall, heat pump beside it.
    let bat_lo: P3 = (8.15, 0.6, 0.0);
    let bat_hi: P3 = (8.8, 1.9, 1.9);
    let battery = i.cube(bat_lo, bat_hi);
    let soc = f.battery_soc.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
    let bat_gauge_bg = i.on_side(8.802, 1.05, 0.35, 1.45, 1.6);
    let bat_gauge = i.on_side(8.804, 1.05, 0.35, 1.45, 0.35 + 1.25 * soc);
    let hp = i.cube((8.3, 3.15, 0.0), (9.55, 4.55, 1.15));
    let fan = i.disc_side(9.552, 3.85, 0.58, 0.4);
    let fan_inner = i.disc_side(9.554, 3.85, 0.58, 0.12);
    let hp_on = heat.as_ref().is_some_and(|h| h.w > 50.0);
    // Grid: a pole at the back left.
    let pole = i.cube((-2.4, 6.8, 0.0), (-2.2, 7.0, 4.3));
    let bar = i.cube((-2.45, 6.4, 3.95), (-2.15, 7.4, 4.08));
    // Trees.
    let tree1 = i.p((-2.5, 4.0, 2.3));
    let trunk1 = i.cube((-2.58, 3.92, 0.0), (-2.42, 4.08, 1.4));
    let tree2 = i.p((10.1, 8.3, 1.5));
    let trunk2 = i.cube((10.04, 8.24, 0.0), (10.16, 8.36, 0.9));
    let r1 = 1.05 * i.s;
    let r2 = 0.75 * i.s;

    // ---------------- Car (along x, rear at x1 facing the viewer's right)
    let (cx0, cy0, cy1) = (0.7, 7.15, 8.95);
    let prof: [(f64, f64); 9] = [
        (0.0, 0.33),
        (0.0, 0.78),
        (0.18, 0.93),
        (1.15, 1.0),
        (1.85, 1.5),
        (3.15, 1.52),
        (3.8, 1.06),
        (4.25, 0.98),
        (4.25, 0.33),
    ];
    let cp = |k: usize, y: f64| -> P3 { (cx0 + prof[k].0, y, prof[k].1) };
    let mut car_tops: Vec<(String, &'static str)> = Vec::new();
    for k in 0..prof.len() - 1 {
        let (a, b) = (prof[k], prof[k + 1]);
        let (dx, dz) = (b.0 - a.0, b.1 - a.1);
        // Outward normal of the segment (left of the direction of travel along the profile).
        let (nx, nz) = (-dz, dx);
        if nx + nz <= 0.02 || k == prof.len() - 2 {
            continue;
        }
        let glass = k == 3 || k == 5;
        let fill = if glass {
            "#3b4457"
        } else if k == 4 {
            "#ffffff"
        } else {
            "#f3f5f8"
        };
        car_tops.push((
            i.pts(&[cp(k, cy0), cp(k + 1, cy0), cp(k + 1, cy1), cp(k, cy1)]),
            fill,
        ));
    }
    let car_side = i.pts(&prof.iter().map(|(x, z)| (cx0 + x, cy1, *z)).collect::<Vec<_>>());
    let car_rear = i.pts(&[cp(7, cy0), cp(8, cy0), cp(8, cy1), cp(7, cy1)]);
    let car_glass = i.pts(&[
        (cx0 + 1.3, cy1 + 0.005, 1.02),
        (cx0 + 1.86, cy1 + 0.005, 1.42),
        (cx0 + 3.1, cy1 + 0.005, 1.44),
        (cx0 + 3.62, cy1 + 0.005, 1.05),
    ]);
    let car_pillar = i.path(&[(cx0 + 2.5, cy1 + 0.01, 1.03), (cx0 + 2.48, cy1 + 0.01, 1.44)]);
    let car_line = i.path(&[(cx0 + 0.25, cy1 + 0.01, 0.62), (cx0 + 4.1, cy1 + 0.01, 0.66)]);
    let wheels: Vec<(String, String)> = [0.95, 3.35]
        .iter()
        .map(|x| {
            (
                i.disc_front(cy1 + 0.02, cx0 + x, 0.36, 0.36),
                i.disc_front(cy1 + 0.03, cx0 + x, 0.36, 0.17),
            )
        })
        .collect();
    let car_shadow = i.pts(&[
        (cx0 - 0.15, cy0 - 0.1, 0.0),
        (cx0 + 4.45, cy0 - 0.1, 0.0),
        (cx0 + 4.45, cy1 + 0.25, 0.0),
        (cx0 - 0.15, cy1 + 0.25, 0.0),
    ]);
    let tail = i.on_side(cx0 + 4.252, cy0 + 0.15, 0.82, cy1 - 0.15, 0.9);
    let port = i.on_side(cx0 + 4.254, 7.45, 0.6, 7.8, 0.78);
    let charging = car_w > 50.0;

    // ---------------- Flows (paths along walls and cables)
    let mut flowv: Vec<Flow> = Vec::new();
    let pv_path = i.path(&[(5.95, 6.4, 3.05), (5.95, 6.24, 1.9)]);
    if f.has_pv {
        flowv.push(Flow {
            d: pv_path.clone(),
            color: SOLAR,
            w: f.pv_w.max(0.0),
            reverse: false,
        });
    }
    let bat_path = i.path(&[
        (6.35, 6.24, 1.2),
        (8.0, 6.24, 1.2),
        (8.02, 6.0, 0.55),
        (8.02, 1.9, 0.55),
        (8.15, 1.25, 0.55),
    ]);
    if f.has_battery {
        flowv.push(Flow {
            d: bat_path.clone(),
            color: BATTERY,
            w: f.battery_w,
            reverse: f.battery_w < 0.0,
        });
    }
    let hp_path = i.path(&[
        (6.35, 6.24, 1.45),
        (8.0, 6.24, 1.45),
        (8.02, 6.0, 0.85),
        (8.02, 3.85, 0.85),
        (8.3, 3.85, 0.85),
    ]);
    if let Some(h) = &heat {
        flowv.push(Flow {
            d: hp_path.clone(),
            color: BRAND,
            w: h.w.max(0.0),
            reverse: false,
        });
    }
    let wb_path = i.path(&[(5.55, 6.24, 1.3), (4.8, 6.2, 1.3)]);
    let cable = i.path(&[
        (4.55, 6.16, 0.95),
        (4.6, 6.6, 0.05),
        (5.15, 7.2, 0.05),
        (cx0 + 4.27, 7.62, 0.69),
    ]);
    if car.is_some() {
        flowv.push(Flow {
            d: wb_path.clone(),
            color: BRAND,
            w: car_w,
            reverse: false,
        });
    }
    let grid_path = i.path(&[
        (-2.3, 6.9, 0.03),
        (-0.3, 6.3, 0.03),
        (5.95, 6.3, 0.03),
        (5.95, 6.24, 1.0),
    ]);
    flowv.push(Flow {
        d: grid_path.clone(),
        color: GRID,
        w: f.grid_w,
        reverse: f.grid_w < 0.0,
    });

    // ---------------- Chips (positions in % of the picture)
    let at = |p: P3| {
        let (x, y) = i.p(p);
        (x / W * 100.0, y / H * 100.0)
    };
    let mut chips: Vec<Chip> = Vec::new();
    if f.has_pv {
        let (x, y) = at((3.2, 3.6, 5.6));
        chips.push(Chip {
            x,
            y,
            label: l.t("solar").into(),
            value: fmt::power_str(l, f.pv_w.max(0.0)),
            note: String::new(),
            color: SOLAR,
        });
    }
    {
        let (x, y) = at((1.7, 6.0, 3.0));
        chips.push(Chip {
            x,
            y,
            label: l.t("house").into(),
            value: fmt::power_str(l, house_w.max(0.0)),
            note: String::new(),
            color: BRAND,
        });
    }
    if f.has_battery {
        let (x, y) = at((9.6, 0.4, 2.5));
        let note = if f.battery_w > 50.0 {
            format!("+{}", fmt::power_str(l, f.battery_w))
        } else if f.battery_w < -50.0 {
            format!("−{}", fmt::power_str(l, -f.battery_w))
        } else {
            String::new()
        };
        chips.push(Chip {
            x,
            y,
            label: l.t("battery").into(),
            value: format!("{:.0} %", soc * 100.0),
            note,
            color: BATTERY,
        });
    }
    if let Some(h) = &heat {
        let (x, y) = at((10.4, 4.6, 1.5));
        chips.push(Chip {
            x,
            y,
            label: l.t("heat").into(),
            value: fmt::power_str(l, h.w.max(0.0)),
            note: h.temperature.map(|t| format!("{t:.0} °C")).unwrap_or_default(),
            color: BRAND,
        });
    }
    if let Some(v) = &car {
        let (x, y) = at((2.0, 9.6, 1.6));
        chips.push(Chip {
            x,
            y,
            label: if v.name.is_empty() {
                l.t("car").into()
            } else {
                v.name.clone()
            },
            value: v.soc.map(|s| format!("{s:.0} %")).unwrap_or_else(|| "–".into()),
            note: if charging {
                format!("+{}", fmt::power_str(l, car_w))
            } else {
                String::new()
            },
            color: BRAND,
        });
    }
    {
        let (x, y) = at((-2.3, 6.9, 4.7));
        let note = if f.grid_w > 50.0 {
            l.t("drawing").to_string()
        } else if f.grid_w < -50.0 {
            l.t("feeding_in").to_string()
        } else {
            String::new()
        };
        chips.push(Chip {
            x,
            y,
            label: l.t("grid").into(),
            value: fmt::power_str(l, f.grid_w.abs()),
            note,
            color: GRID,
        });
    }

    // Colours of the materials, dimmed towards night.
    let dim = |c: (u8, u8, u8)| -> String {
        let k = 0.62 + 0.38 * day;
        let tint = (34.0, 44.0, 84.0);
        let m = |v: u8, t: f64| {
            ((f64::from(v) * k) + t * (1.0 - k) * 0.6)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        format!(
            "#{:02x}{:02x}{:02x}",
            m(c.0, tint.0),
            m(c.1, tint.1),
            m(c.2, tint.2)
        )
    };
    let c_ground_top = dim((222, 233, 216));
    let c_ground_l = dim((196, 210, 190));
    let c_ground_r = dim((178, 192, 172));
    let c_drive = dim((214, 217, 222));
    let c_stone = dim((228, 230, 233));
    let c_wall_f = dim((247, 244, 239));
    let c_wall_s = dim((226, 221, 213));
    let c_plinth_f = dim((190, 186, 180));
    let c_plinth_s = dim((170, 166, 160));
    let c_roof_b = dim((122, 128, 146));
    let c_roof_f = dim((84, 91, 110));
    let c_fascia = dim((60, 65, 80));
    let c_panel = dim((30, 44, 78));
    let c_door = dim((92, 78, 66));
    let c_box_t = dim((250, 250, 251));
    let c_box_f = dim((236, 238, 241));
    let c_box_s = dim((214, 218, 224));
    let c_pole = dim((120, 104, 88));
    let c_tree = dim((132, 178, 120));
    let c_tree_dark = dim((96, 146, 92));
    let c_trunk = dim((128, 100, 78));
    let glass_day = dim((178, 199, 224));
    let led = if charging {
        BRAND
    } else if car_plugged {
        BATTERY
    } else {
        "#c9ced6"
    };
    let night_text = dark_sky(elevation);
    rsx! {
        div { class: if night_text { "scene night" } else { "scene" },
            svg { class: "house", view_box: "0 0 {W} {H}", role: "img",
                defs {
                    radialGradient { id: "tree-g", cx: "35%", cy: "30%", r: "75%",
                        stop { offset: "0%", "stop-color": "{c_tree}" }
                        stop { offset: "100%", "stop-color": "{c_tree_dark}" }
                    }
                    linearGradient { id: "panel-g", x1: "0", y1: "0", x2: "1", y2: "1",
                        stop { offset: "0%", "stop-color": "#4a6297", "stop-opacity": "{0.55 * day}" }
                        stop { offset: "60%", "stop-color": "{c_panel}", "stop-opacity": "0" }
                    }
                    linearGradient { id: "glass-g", x1: "0", y1: "0", x2: "1", y2: "1",
                        stop { offset: "0%", "stop-color": "#ffffff", "stop-opacity": "0.55" }
                        stop { offset: "45%", "stop-color": "#ffffff", "stop-opacity": "0" }
                    }
                    filter { id: "soft", x: "-20%", y: "-20%", width: "140%", height: "140%",
                        feGaussianBlur { std_deviation: "6" }
                    }
                    filter { id: "glow", x: "-50%", y: "-50%", width: "200%", height: "200%",
                        feGaussianBlur { std_deviation: "3.5" }
                    }
                }
                // Ground.
                polygon { points: "{ground_left}", fill: "{c_ground_l}" }
                polygon { points: "{ground_left_corner}", fill: "{c_ground_l}" }
                polygon { points: "{ground_corner}", fill: "{c_ground_r}" }
                polygon { points: "{ground_right}", fill: "{c_ground_r}" }
                polygon { points: "{ground_top}", fill: "{c_ground_top}" }
                polygon { points: "{drive}", fill: "{c_drive}" }
                for s in path_stones.iter() { polygon { points: "{s}", fill: "{c_stone}" } }
                // Shadow of the house.
                polygon { points: "{i.pts(&[(0.0, 0.0, 0.0), (8.0, 0.0, 0.0), (9.6, 1.0, 0.0), (9.6, 7.2, 0.0), (1.4, 7.2, 0.0), (0.0, 6.0, 0.0)])}", fill: "#1c2340", "fill-opacity": "0.07", filter: "url(#soft)" }
                // Back tree and the grid pole.
                polygon { points: "{trunk1[1]}", fill: "{c_trunk}" }
                polygon { points: "{trunk1[2]}", fill: "{c_trunk}" }
                circle { cx: "{tree1.0}", cy: "{tree1.1}", r: "{r1}", fill: "url(#tree-g)" }
                circle { cx: "{tree1.0 + r1 * 0.55}", cy: "{tree1.1 + r1 * 0.45}", r: "{r1 * 0.7}", fill: "url(#tree-g)" }
                for face in pole.iter() { polygon { points: "{face}", fill: "{c_pole}" } }
                for face in bar.iter() { polygon { points: "{face}", fill: "{c_pole}" } }
                // House.
                polygon { points: "{wall_side}", fill: "{c_wall_s}" }
                polygon { points: "{wall_front}", fill: "{c_wall_f}" }
                polygon { points: "{plinth_front}", fill: "{c_plinth_f}" }
                polygon { points: "{plinth_side}", fill: "{c_plinth_s}" }
                for (x0, z0, x1, z1) in win_front.iter() {
                    polygon { points: "{i.on_front(6.004, *x0, *z0, *x1, *z1)}", fill: "{glass_day}" }
                    polygon { points: "{i.on_front(6.005, *x0, *z0, *x1, *z1)}", fill: "#ffc56b", "fill-opacity": "{glow}" }
                    polygon { points: "{i.on_front(6.006, *x0, *z0, *x1, *z1)}", fill: "url(#glass-g)", "fill-opacity": "{day}" }
                    path { d: "{i.path(&[((x0 + x1) / 2.0, 6.007, *z0), ((x0 + x1) / 2.0, 6.007, *z1)])}", stroke: "{c_wall_f}", "stroke-width": "2" }
                }
                for (y0, z0, y1, z1) in win_side.iter() {
                    polygon { points: "{i.on_side(8.004, *y0, *z0, *y1, *z1)}", fill: "{glass_day}" }
                    polygon { points: "{i.on_side(8.005, *y0, *z0, *y1, *z1)}", fill: "#ffc56b", "fill-opacity": "{glow * 0.85}" }
                    polygon { points: "{i.on_side(8.006, *y0, *z0, *y1, *z1)}", fill: "url(#glass-g)", "fill-opacity": "{day * 0.7}" }
                }
                polygon { points: "{door}", fill: "{c_door}" }
                polygon { points: "{roof_back}", fill: "{c_roof_b}" }
                polygon { points: "{roof_front}", fill: "{c_roof_f}" }
                for p in panels.iter() {
                    polygon { points: "{p}", fill: "{c_panel}" }
                    polygon { points: "{p}", fill: "url(#panel-g)" }
                }
                for d in panel_lines.iter() { path { d: "{d}", stroke: "#3f5486", "stroke-width": "0.8", "stroke-opacity": "0.8" } }
                if f.pv_w > 50.0 {
                    for p in panels.iter() { polygon { points: "{p}", fill: SOLAR, "fill-opacity": "{(f.pv_w / 10_000.0).clamp(0.0, 1.0) * 0.18}" } }
                }
                polygon { points: "{fascia_front}", fill: "{c_fascia}" }
                polygon { points: "{fascia_side}", fill: "{c_fascia}" }
                // Cables (quiet) and power on them (moving).
                path { class: "cable", d: "{pv_path}" }
                path { class: "cable", d: "{bat_path}" }
                if heat.is_some() { path { class: "cable", d: "{hp_path}" } }
                path { class: "cable", d: "{wb_path}" }
                path { class: "cable", d: "{grid_path}" }
                for fl in flowv.iter().filter(|fl| fl.w.abs() > 30.0) {
                    path { class: if fl.reverse { "power rev" } else { "power" }, d: "{fl.d}", stroke: fl.color, style: "--dur:{dur(fl.w)};color:{fl.color}" }
                }
                // Inverter and charger.
                polygon { points: "{inv[0]}", fill: "{c_box_t}" }
                polygon { points: "{inv[1]}", fill: "{c_box_f}" }
                polygon { points: "{inv[2]}", fill: "{c_box_s}" }
                polygon { points: "{wallbox[0]}", fill: "{c_box_t}" }
                polygon { points: "{wallbox[1]}", fill: "#2b3140" }
                polygon { points: "{wallbox[2]}", fill: "#1f2430" }
                circle { cx: "{i.p((4.57, 6.17, 1.42)).0}", cy: "{i.p((4.57, 6.17, 1.42)).1}", r: "2.4", fill: "{led}" }
                // Battery with its charge on the front.
                polygon { points: "{battery[0]}", fill: "{c_box_t}" }
                polygon { points: "{battery[1]}", fill: "{c_box_f}" }
                polygon { points: "{battery[2]}", fill: "{c_box_s}" }
                if f.has_battery {
                    polygon { points: "{bat_gauge_bg}", fill: "#1c2340", "fill-opacity": "0.1" }
                    polygon { points: "{bat_gauge}", fill: BATTERY }
                }
                // Heat pump.
                if heat.is_some() {
                    polygon { points: "{hp[0]}", fill: "{c_box_t}" }
                    polygon { points: "{hp[1]}", fill: "{c_box_f}" }
                    polygon { points: "{hp[2]}", fill: "{c_box_s}" }
                    polygon { points: "{fan}", fill: "#3a4152" }
                    polygon { points: "{fan_inner}", fill: if hp_on { BRAND } else { "#8b93a3" } }
                }
                // Front tree.
                polygon { points: "{trunk2[1]}", fill: "{c_trunk}" }
                polygon { points: "{trunk2[2]}", fill: "{c_trunk}" }
                circle { cx: "{tree2.0}", cy: "{tree2.1}", r: "{r2}", fill: "url(#tree-g)" }
                // Car and its cable.
                if let Some(_v) = &car {
                    polygon { points: "{car_shadow}", fill: "#1c2340", "fill-opacity": "0.12", filter: "url(#soft)" }
                    if car_plugged {
                        path { d: "{cable}", fill: "none", stroke: "#2b3140", "stroke-width": "2.4", "stroke-linecap": "round", "stroke-linejoin": "round" }
                        if charging {
                            path { class: "power", d: "{cable}", stroke: BRAND, style: "--dur:{dur(car_w)};color:{BRAND}" }
                        }
                    }
                    for (d, fill) in car_tops.iter() { polygon { points: "{d}", fill: "{dim_hex(fill, day)}" } }
                    polygon { points: "{car_rear}", fill: "{dim((206, 212, 221))}" }
                    polygon { points: "{car_side}", fill: "{dim((232, 236, 242))}" }
                    polygon { points: "{car_glass}", fill: "#323b4e" }
                    polygon { points: "{car_glass}", fill: "url(#glass-g)", "fill-opacity": "{0.6 * day}" }
                    path { d: "{car_pillar}", stroke: "{dim((232, 236, 242))}", "stroke-width": "2.2" }
                    path { d: "{car_line}", stroke: "#1c2340", "stroke-opacity": "0.12", "stroke-width": "1" }
                    polygon { points: "{tail}", fill: "#e5484d" }
                    polygon { points: "{port}", fill: if charging { BRAND } else if car_plugged { "#2b3140" } else { "#c9ced6" } }
                    for (outer, inner) in wheels.iter() {
                        polygon { points: "{outer}", fill: "#1d2029" }
                        polygon { points: "{inner}", fill: "#9aa2ae" }
                    }
                }
            }
            for c in chips.iter() {
                div { class: "chip-at", style: "left:{c.x:.2}%;top:{c.y:.2}%",
                    div { class: "chip-l", i { style: "background:{c.color}" } "{c.label}" }
                    div { class: "chip-v", "{c.value}" if !c.note.is_empty() { span { " {c.note}" } } }
                }
            }
            // On small screens the values sit under the picture instead of on it.
            div { class: "scene-legend",
                for c in chips.iter() {
                    div {
                        div { class: "chip-l", i { style: "background:{c.color}" } "{c.label}" }
                        div { class: "chip-v", "{c.value}" if !c.note.is_empty() { span { " {c.note}" } } }
                    }
                }
            }
        }
    }
}

fn dim_hex(hex: &str, day: f64) -> String {
    let h = hex.trim_start_matches('#');
    let p = |k: usize| u8::from_str_radix(&h[k..k + 2], 16).unwrap_or(0);
    let k = 0.62 + 0.38 * day;
    let m = |v: u8, t: f64| {
        ((f64::from(v) * k) + t * (1.0 - k) * 0.6)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    format!("#{:02x}{:02x}{:02x}", m(p(0), 34.0), m(p(2), 44.0), m(p(4), 84.0))
}

/// Whether the sky is dark enough for light text (the sky turns ultramarine below 1.5°).
pub fn dark_sky(elevation: f64) -> bool {
    elevation < 1.5
}

/// Sky behind the scene (top, bottom) for a sun elevation, in the colours of the brand:
/// ivory under a faint ultramarine by day, a trace of planning yellow at sunrise and
/// sunset, deep ultramarine at night.
pub fn sky(elevation: f64) -> (String, String) {
    let stops_top: [(f64, (f64, f64, f64)); 5] = [
        (-12.0, (11.0, 10.0, 74.0)),
        (0.0, (40.0, 36.0, 150.0)),
        (3.0, (240.0, 236.0, 238.0)),
        (10.0, (230.0, 229.0, 246.0)),
        (35.0, (221.0, 220.0, 246.0)),
    ];
    let stops_bottom: [(f64, (f64, f64, f64)); 5] = [
        (-12.0, (25.0, 20.0, 120.0)),
        (0.0, (96.0, 86.0, 186.0)),
        (3.0, (250.0, 233.0, 186.0)),
        (10.0, (250.0, 245.0, 232.0)),
        (35.0, (250.0, 247.0, 239.0)),
    ];
    let pick = |stops: &[(f64, (f64, f64, f64))]| -> String {
        let e = elevation;
        let c = if e <= stops[0].0 {
            stops[0].1
        } else if e >= stops[stops.len() - 1].0 {
            stops[stops.len() - 1].1
        } else {
            let k = stops.windows(2).position(|w| e <= w[1].0).unwrap_or(0);
            let (a, b) = (stops[k], stops[k + 1]);
            let t = (e - a.0) / (b.0 - a.0);
            (
                a.1.0 + (b.1.0 - a.1.0) * t,
                a.1.1 + (b.1.1 - a.1.1) * t,
                a.1.2 + (b.1.2 - a.1.2) * t,
            )
        };
        format!("rgb({:.0},{:.0},{:.0})", c.0, c.1, c.2)
    };
    (pick(&stops_top), pick(&stops_bottom))
}
