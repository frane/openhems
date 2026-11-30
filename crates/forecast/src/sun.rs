//! Sun position and irradiance on tilted planes.

use core::f64::consts::PI;

use jiff::Timestamp;

const DEG: f64 = PI / 180.0;

/// Solar position at an instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunPosition {
    /// Zenith angle in degrees (0 = overhead, > 90 = below the horizon).
    pub zenith: f64,
    /// Azimuth in degrees clockwise from north.
    pub azimuth: f64,
    /// Day of year (1–366) for the extraterrestrial irradiance.
    pub day_of_year: f64,
}

impl SunPosition {
    pub fn elevation(&self) -> f64 {
        90.0 - self.zenith
    }

    pub fn is_up(&self) -> bool {
        self.zenith < 90.0
    }
}

/// Low-precision solar position (error well below 0.5°, enough for energy forecasts).
pub fn position(t: Timestamp, latitude: f64, longitude: f64) -> SunPosition {
    let jd = t.as_second() as f64 / 86400.0 + f64::from(t.subsec_nanosecond()) / 86_400e9 + 2_440_587.5;
    let n = jd - 2_451_545.0;
    let l = (280.460 + 0.985_647_4 * n).rem_euclid(360.0);
    let g = ((357.528 + 0.985_600_3 * n).rem_euclid(360.0)) * DEG;
    let lambda = (l + 1.915 * g.sin() + 0.020 * (2.0 * g).sin()) * DEG;
    let eps = (23.439 - 0.000_000_4 * n) * DEG;
    let ra = (eps.cos() * lambda.sin()).atan2(lambda.cos());
    let dec = (eps.sin() * lambda.sin()).asin();
    let gmst_hours = (18.697_374_558 + 24.065_709_824_419_08 * n).rem_euclid(24.0);
    let lst = gmst_hours * 15.0 + longitude;
    let ha = ((lst - ra / DEG).rem_euclid(360.0)) * DEG;
    let lat = latitude * DEG;
    let cos_z = (lat.sin() * dec.sin() + lat.cos() * dec.cos() * ha.cos()).clamp(-1.0, 1.0);
    let zenith = cos_z.acos() / DEG;
    let az = ha.sin().atan2(ha.cos() * lat.sin() - dec.tan() * lat.cos()) / DEG + 180.0;
    let day_of_year = (n.rem_euclid(365.25) + 1.0).floor();
    SunPosition {
        zenith,
        azimuth: az.rem_euclid(360.0),
        day_of_year,
    }
}

/// Extraterrestrial normal irradiance (W/m²).
pub fn extraterrestrial(day_of_year: f64) -> f64 {
    1361.0 * (1.0 + 0.033 * (2.0 * PI * day_of_year / 365.0).cos())
}

/// Irradiance components on the horizontal (W/m²).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Irradiance {
    /// Global horizontal.
    pub ghi: f64,
    /// Direct normal.
    pub dni: f64,
    /// Diffuse horizontal.
    pub dhi: f64,
}

/// Splits global horizontal irradiance into direct and diffuse (Erbs correlation).
pub fn decompose(ghi: f64, sun: &SunPosition) -> Irradiance {
    let cos_z = (sun.zenith * DEG).cos();
    if ghi <= 0.0 || cos_z <= 0.0 {
        return Irradiance {
            ghi: ghi.max(0.0),
            dni: 0.0,
            dhi: ghi.max(0.0),
        };
    }
    let kt = (ghi / (extraterrestrial(sun.day_of_year) * cos_z.max(0.065))).clamp(0.0, 1.0);
    let kd = if kt <= 0.22 {
        1.0 - 0.09 * kt
    } else if kt <= 0.80 {
        0.9511 - 0.1604 * kt + 4.388 * kt.powi(2) - 16.638 * kt.powi(3) + 12.336 * kt.powi(4)
    } else {
        0.165
    };
    let dhi = ghi * kd;
    let dni = ((ghi - dhi) / cos_z.max(0.065)).clamp(0.0, 1100.0);
    Irradiance { ghi, dni, dhi }
}

/// Cosine of the angle of incidence on a plane.
pub fn cos_incidence(sun: &SunPosition, tilt: f64, azimuth: f64) -> f64 {
    let (z, t) = (sun.zenith * DEG, tilt * DEG);
    z.cos() * t.cos() + z.sin() * t.sin() * ((sun.azimuth - azimuth) * DEG).cos()
}

/// Plane-of-array irradiance (Hay–Davies sky model plus ground reflection), W/m².
pub fn plane_of_array(irr: &Irradiance, sun: &SunPosition, tilt: f64, azimuth: f64, albedo: f64) -> f64 {
    if irr.ghi <= 0.0 {
        return 0.0;
    }
    let cos_aoi = cos_incidence(sun, tilt, azimuth).max(0.0);
    let cos_z = (sun.zenith * DEG).cos();
    let beam = if sun.is_up() { irr.dni * cos_aoi } else { 0.0 };
    let ai = (irr.dni / extraterrestrial(sun.day_of_year)).clamp(0.0, 1.0);
    let rb = if cos_z > 0.0 {
        cos_aoi / cos_z.max(0.087)
    } else {
        0.0
    };
    let tilt_r = tilt * DEG;
    let sky = irr.dhi * (ai * rb + (1.0 - ai) * (1.0 + tilt_r.cos()) / 2.0);
    let ground = irr.ghi * albedo * (1.0 - tilt_r.cos()) / 2.0;
    (beam + sky + ground).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn berlin_midsummer_noon() {
        // Solar noon in Berlin (13.4° E) is about 11:06 UTC.
        let s = position("2026-06-21T11:06:00Z".parse().unwrap(), 52.52, 13.40);
        assert!((s.elevation() - 60.9).abs() < 0.5, "{}", s.elevation());
        assert!((s.azimuth - 180.0).abs() < 3.0, "{}", s.azimuth);
        let morning = position("2026-06-21T04:00:00Z".parse().unwrap(), 52.52, 13.40);
        assert!(morning.azimuth < 90.0 && morning.is_up(), "{morning:?}");
        let night = position("2026-06-21T22:00:00Z".parse().unwrap(), 52.52, 13.40);
        assert!(!night.is_up());
    }

    #[test]
    fn poa_south_beats_north() {
        let s = position("2026-03-20T11:00:00Z".parse().unwrap(), 52.52, 13.40);
        let irr = decompose(500.0, &s);
        assert!(irr.dni > 0.0 && irr.dhi > 0.0);
        let south = plane_of_array(&irr, &s, 35.0, 180.0, 0.2);
        let north = plane_of_array(&irr, &s, 35.0, 0.0, 0.2);
        let flat = plane_of_array(&irr, &s, 0.0, 180.0, 0.2);
        assert!(south > flat && flat > north, "{south} {flat} {north}");
        assert!((flat - 500.0).abs() < 5.0, "{flat}");
    }
}
