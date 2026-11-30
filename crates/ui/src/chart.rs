//! Time-series charts as inline SVG.

use std::fmt::Write;

use jiff::Timestamp;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Line,
    /// Filled area from zero.
    Area,
    /// Bars per step, positive up and negative down.
    Bars,
    /// Step line (prices).
    Step,
}

pub struct Series {
    pub name: String,
    pub color: &'static str,
    pub kind: Kind,
    /// (start, value); for steps and bars the value holds until the next point.
    pub points: Vec<(Timestamp, f64)>,
    /// Plot against the right axis.
    pub right: bool,
}

pub struct Chart {
    pub width: f64,
    pub height: f64,
    pub from: Timestamp,
    pub to: Timestamp,
    pub series: Vec<Series>,
    pub left_unit: &'static str,
    pub right_unit: &'static str,
    /// Vertical marker (now).
    pub marker: Option<Timestamp>,
    pub tz: jiff::tz::TimeZone,
}

fn nice(max: f64) -> f64 {
    if max <= 0.0 {
        return 1.0;
    }
    let e = 10f64.powf(max.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if m * e >= max {
            return m * e;
        }
    }
    10.0 * e
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

impl Chart {
    fn range(&self, right: bool) -> (f64, f64) {
        let vals = self
            .series
            .iter()
            .filter(|s| s.right == right)
            .flat_map(|s| s.points.iter().map(|p| p.1));
        let (mut lo, mut hi) = (0.0f64, 0.0f64);
        for v in vals.filter(|v| v.is_finite()) {
            lo = lo.min(v);
            hi = hi.max(v);
        }
        let hi = nice(hi);
        let lo = if lo < 0.0 { -nice(-lo) } else { 0.0 };
        (lo, hi.max(lo + 1e-9))
    }

    pub fn render(&self) -> String {
        let (pl, pr, pt, pb) = (48.0, 48.0, 10.0, 26.0);
        let (w, h) = (self.width, self.height);
        let iw = w - pl - pr;
        let ih = h - pt - pb;
        let t0 = self.from.as_second() as f64;
        let t1 = (self.to.as_second() as f64).max(t0 + 1.0);
        let x = |t: Timestamp| pl + (t.as_second() as f64 - t0) / (t1 - t0) * iw;
        let (ll, lh) = self.range(false);
        let (rl, rh) = self.range(true);
        let y = |v: f64, right: bool| {
            let (lo, hi) = if right { (rl, rh) } else { (ll, lh) };
            pt + ih - (v - lo) / (hi - lo) * ih
        };
        let mut s = String::new();
        let _ = write!(
            s,
            r#"<svg class="chart" viewBox="0 0 {w} {h}" preserveAspectRatio="none" role="img" xmlns="http://www.w3.org/2000/svg">"#
        );
        // Grid and axes.
        for i in 0..=4 {
            let v = ll + (lh - ll) * f64::from(i) / 4.0;
            let yy = y(v, false);
            let _ = write!(
                s,
                r#"<line x1="{pl}" x2="{}" y1="{yy:.1}" y2="{yy:.1}" class="grid"/>"#,
                w - pr
            );
            let _ = write!(
                s,
                r#"<text x="{}" y="{:.1}" class="axis" text-anchor="end">{}</text>"#,
                pl - 4.0,
                yy + 4.0,
                fmt_num(v)
            );
            if self.series.iter().any(|s| s.right) {
                let rv = rl + (rh - rl) * f64::from(i) / 4.0;
                let _ = write!(
                    s,
                    r#"<text x="{}" y="{:.1}" class="axis">{}</text>"#,
                    w - pr + 4.0,
                    yy + 4.0,
                    fmt_num(rv)
                );
            }
        }
        let _ = write!(
            s,
            r#"<text x="4" y="{}" class="axis">{}</text>"#,
            pt + 8.0,
            self.left_unit
        );
        if self.series.iter().any(|s| s.right) {
            let _ = write!(
                s,
                r#"<text x="{}" y="{}" class="axis" text-anchor="end">{}</text>"#,
                w - 2.0,
                pt + 8.0,
                self.right_unit
            );
        }
        // Time ticks every 3, 6 or 24 hours.
        let span_h = (t1 - t0) / 3600.0;
        let step_h = if span_h <= 26.0 {
            3
        } else if span_h <= 50.0 {
            6
        } else {
            24
        };
        let mut t = (t0 as i64 / 3600 + 1) * 3600;
        while (t as f64) < t1 {
            let ts = Timestamp::from_second(t).unwrap_or(self.from);
            let z = ts.to_zoned_datetime(self.tz.clone());
            if z.hour() as i64 % step_h == 0 {
                let xx = x(ts);
                let label = if z.hour() == 0 {
                    format!("{:02}.{:02}.", z.day(), z.month())
                } else {
                    format!("{:02}:00", z.hour())
                };
                let _ = write!(
                    s,
                    r#"<line x1="{xx:.1}" x2="{xx:.1}" y1="{pt}" y2="{}" class="grid"/>"#,
                    pt + ih
                );
                let _ = write!(
                    s,
                    r#"<text x="{xx:.1}" y="{}" class="axis" text-anchor="middle">{label}</text>"#,
                    h - 8.0
                );
            }
            t += 3600;
        }
        // Zero line.
        if ll < 0.0 {
            let z = y(0.0, false);
            let _ = write!(
                s,
                r#"<line x1="{pl}" x2="{}" y1="{z:.1}" y2="{z:.1}" class="zero"/>"#,
                w - pr
            );
        }
        for se in &self.series {
            let pts: Vec<&(Timestamp, f64)> = se.points.iter().filter(|p| p.1.is_finite()).collect();
            if pts.is_empty() {
                continue;
            }
            match se.kind {
                Kind::Bars => {
                    for (i, p) in pts.iter().enumerate() {
                        let next = pts
                            .get(i + 1)
                            .map_or_else(|| x(p.0) + iw / pts.len() as f64, |n| x(n.0));
                        let (x0, x1) = (x(p.0), next);
                        let (ya, yb) = (y(p.1, se.right), y(0.0, se.right));
                        let _ = write!(
                            s,
                            r#"<rect x="{x0:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{}" opacity="0.8"><title>{}</title></rect>"#,
                            ya.min(yb),
                            (x1 - x0 - 0.5).max(0.5),
                            (ya - yb).abs(),
                            se.color,
                            esc(&format!("{} {}", se.name, fmt_num(p.1)))
                        );
                    }
                }
                Kind::Line | Kind::Area | Kind::Step => {
                    let mut d = String::new();
                    for (i, p) in pts.iter().enumerate() {
                        let (px, py) = (x(p.0), y(p.1, se.right));
                        if i == 0 {
                            let _ = write!(d, "M{px:.1},{py:.1}");
                        } else if se.kind == Kind::Step {
                            let _ = write!(d, " H{px:.1} V{py:.1}");
                        } else {
                            let _ = write!(d, " L{px:.1},{py:.1}");
                        }
                    }
                    if se.kind == Kind::Step
                        && let Some(last) = pts.last()
                    {
                        let _ = write!(d, " H{:.1}", (x(last.0) + iw / pts.len() as f64).min(w - pr));
                    }
                    if se.kind == Kind::Area {
                        let z = y(0.0, se.right);
                        let area = format!(
                            "{d} L{:.1},{z:.1} L{:.1},{z:.1} Z",
                            x(pts[pts.len() - 1].0),
                            x(pts[0].0)
                        );
                        let _ = write!(s, r#"<path d="{area}" fill="{}" opacity="0.25"/>"#, se.color);
                    }
                    let _ = write!(
                        s,
                        r#"<path d="{d}" fill="none" stroke="{}" stroke-width="1.6"><title>{}</title></path>"#,
                        se.color,
                        esc(&se.name)
                    );
                }
            }
        }
        if let Some(m) = self.marker
            && m >= self.from
            && m <= self.to
        {
            let xx = x(m);
            let _ = write!(
                s,
                r#"<line x1="{xx:.1}" x2="{xx:.1}" y1="{pt}" y2="{}" class="now"/>"#,
                pt + ih
            );
        }
        s.push_str("</svg>");
        // Legend.
        s.push_str(r#"<div class="legend">"#);
        for se in &self.series {
            let _ = write!(
                s,
                r#"<span><i style="background:{}"></i>{}</span>"#,
                se.color,
                esc(&se.name)
            );
        }
        s.push_str("</div>");
        s
    }
}

pub fn fmt_num(v: f64) -> String {
    let a = v.abs();
    if a >= 10_000.0 {
        format!("{:.0}k", v / 1000.0)
    } else if a >= 1000.0 {
        format!("{:.1}k", v / 1000.0)
    } else if a >= 10.0 || a == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders() {
        let t0: Timestamp = "2026-11-30T00:00:00Z".parse().unwrap();
        let pts: Vec<(Timestamp, f64)> = (0..24)
            .map(|h| {
                (
                    Timestamp::from_second(t0.as_second() + h * 3600).unwrap(),
                    (h as f64 - 12.0) * 100.0,
                )
            })
            .collect();
        let c = Chart {
            width: 600.0,
            height: 200.0,
            from: t0,
            to: Timestamp::from_second(t0.as_second() + 86_400).unwrap(),
            series: vec![
                Series {
                    name: "Grid".into(),
                    color: "#c33",
                    kind: Kind::Area,
                    points: pts.clone(),
                    right: false,
                },
                Series {
                    name: "Price".into(),
                    color: "#36c",
                    kind: Kind::Step,
                    points: pts.iter().map(|p| (p.0, 0.3)).collect(),
                    right: true,
                },
                Series {
                    name: "Battery".into(),
                    color: "#3a3",
                    kind: Kind::Bars,
                    points: pts,
                    right: false,
                },
            ],
            left_unit: "W",
            right_unit: "€/kWh",
            marker: Some(Timestamp::from_second(t0.as_second() + 3600 * 10).unwrap()),
            tz: jiff::tz::TimeZone::UTC,
        };
        let s = c.render();
        assert!(s.starts_with("<svg"));
        assert!(s.contains("class=\"now\""));
        assert_eq!(nice(1234.0), 2000.0);
        assert_eq!(fmt_num(1500.0), "1.5k");
    }
}
