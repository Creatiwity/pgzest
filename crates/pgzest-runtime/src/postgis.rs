//! PostGIS `geometry` and `geography` as [`geo_types`] (feature `postgis`).
//!
//! Values travel as EWKB, PostGIS's binary form: [`Spatial<T>`] carries the
//! geometry and its SRID. The generated code picks `T` from the column's
//! type modifier: `geography(Point, 4326)` gives `Spatial<Point<f64>>`, a
//! column or an expression without one `Spatial<Geometry<f64>>`.
//!
//! `geo-types` is two-dimensional: a geometry with Z or M coordinates is a
//! decoding error, never a silently dropped coordinate.

use std::error::Error as StdError;

/// The `geo-types` the generated code names: no version to keep in step.
pub use geo_types;

use geo_types::{
    Coord, Geometry, GeometryCollection, LineString, MultiLineString, MultiPoint, MultiPolygon,
    Point, Polygon,
};
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type, private::BytesMut, to_sql_checked};

type BoxError = Box<dyn StdError + Sync + Send>;

/// A PostGIS value: a geometry and its SRID (`None`: SRID 0, unknown).
///
/// Sent without an SRID, a `geography` takes 4326 (PostGIS's default),
/// whereas a `geometry` column constrained to an SRID refuses it: give it
/// with [`Spatial::with_srid`].
#[derive(Debug, Clone, PartialEq)]
pub struct Spatial<T> {
    pub geometry: T,
    pub srid: Option<i32>,
}

impl<T> Spatial<T> {
    pub fn new(geometry: T) -> Self {
        Spatial {
            geometry,
            srid: None,
        }
    }

    pub fn with_srid(geometry: T, srid: i32) -> Self {
        Spatial {
            geometry,
            srid: Some(srid),
        }
    }
}

impl<T> From<T> for Spatial<T> {
    fn from(geometry: T) -> Self {
        Spatial::new(geometry)
    }
}

impl<T> std::ops::Deref for Spatial<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.geometry
    }
}

fn is_postgis(ty: &Type) -> bool {
    matches!(ty.name(), "geometry" | "geography")
}

impl<'a, T> FromSql<'a> for Spatial<T>
where
    T: TryFrom<Geometry<f64>>,
{
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, BoxError> {
        let mut r = Reader { buf: raw, at: 0 };
        let (geometry, srid) = r.geometry(true)?;
        if r.at != raw.len() {
            return Err(format!("EWKB: {} trailing byte(s)", raw.len() - r.at).into());
        }
        let kind = kind_name(&geometry);
        let geometry = T::try_from(geometry).map_err(|_| {
            format!(
                "EWKB: a {kind} where {} is expected",
                std::any::type_name::<T>()
            )
        })?;
        Ok(Spatial { geometry, srid })
    }

    fn accepts(ty: &Type) -> bool {
        is_postgis(ty)
    }
}

impl<T> ToSql for Spatial<T>
where
    T: Clone + Into<Geometry<f64>> + std::fmt::Debug,
{
    fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
        write_geometry(&self.geometry.clone().into(), self.srid, out);
        Ok(IsNull::No)
    }

    fn accepts(ty: &Type) -> bool {
        is_postgis(ty)
    }

    to_sql_checked!();
}

// ── EWKB ──────────────────────────────────────────────────────────────────────

const SRID_FLAG: u32 = 0x2000_0000;
const Z_FLAG: u32 = 0x8000_0000;
const M_FLAG: u32 = 0x4000_0000;

fn kind_name(g: &Geometry<f64>) -> &'static str {
    match g {
        Geometry::Point(_) => "Point",
        Geometry::LineString(_) => "LineString",
        Geometry::Polygon(_) => "Polygon",
        Geometry::MultiPoint(_) => "MultiPoint",
        Geometry::MultiLineString(_) => "MultiLineString",
        Geometry::MultiPolygon(_) => "MultiPolygon",
        Geometry::GeometryCollection(_) => "GeometryCollection",
        Geometry::Line(_) => "Line",
        Geometry::Rect(_) => "Rect",
        Geometry::Triangle(_) => "Triangle",
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], BoxError> {
        let bytes = self
            .buf
            .get(self.at..self.at + N)
            .ok_or("EWKB: truncated value")?;
        self.at += N;
        Ok(bytes.try_into().expect("N bytes"))
    }

    fn u32(&mut self, le: bool) -> Result<u32, BoxError> {
        let b = self.take::<4>()?;
        Ok(if le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }

    fn f64(&mut self, le: bool) -> Result<f64, BoxError> {
        let b = self.take::<8>()?;
        Ok(if le {
            f64::from_le_bytes(b)
        } else {
            f64::from_be_bytes(b)
        })
    }

    fn coord(&mut self, le: bool) -> Result<Coord<f64>, BoxError> {
        Ok(Coord {
            x: self.f64(le)?,
            y: self.f64(le)?,
        })
    }

    fn count(&mut self, le: bool) -> Result<usize, BoxError> {
        let n = self.u32(le)? as usize;
        // Each element takes at least 16 bytes (a coordinate) or 9 (a
        // header): a count beyond the remaining bytes is corrupt.
        if n > self.buf.len().saturating_sub(self.at) {
            return Err("EWKB: count beyond the value".into());
        }
        Ok(n)
    }

    fn line(&mut self, le: bool) -> Result<LineString<f64>, BoxError> {
        let n = self.count(le)?;
        (0..n)
            .map(|_| self.coord(le))
            .collect::<Result<Vec<_>, _>>()
            .map(LineString)
    }

    fn polygon(&mut self, le: bool) -> Result<Polygon<f64>, BoxError> {
        let n = self.count(le)?;
        let mut rings = (0..n)
            .map(|_| self.line(le))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter();
        let exterior = rings.next().unwrap_or_else(|| LineString(Vec::new()));
        Ok(Polygon::new(exterior, rings.collect()))
    }

    /// A geometry and, at the top level, its SRID.
    fn geometry(&mut self, top: bool) -> Result<(Geometry<f64>, Option<i32>), BoxError> {
        let le = match self.take::<1>()?[0] {
            0 => false,
            1 => true,
            b => return Err(format!("EWKB: byte order {b}").into()),
        };
        let header = self.u32(le)?;
        if header & (Z_FLAG | M_FLAG) != 0 {
            return Err(
                "EWKB: Z or M coordinates, which geo-types cannot hold (declare a type override)"
                    .into(),
            );
        }
        let srid = if header & SRID_FLAG != 0 {
            let s = self.u32(le)? as i32;
            (top && s != 0).then_some(s)
        } else {
            None
        };
        let kind = header & 0x0FFF_FFFF;
        if kind > 1000 {
            return Err("EWKB: ISO Z/M geometry, which geo-types cannot hold".into());
        }
        let g = match kind {
            1 => {
                let c = self.coord(le)?;
                if c.x.is_nan() && c.y.is_nan() {
                    return Err("EWKB: empty point, which geo-types cannot hold".into());
                }
                Geometry::Point(Point(c))
            }
            2 => Geometry::LineString(self.line(le)?),
            3 => Geometry::Polygon(self.polygon(le)?),
            4..=7 => {
                let n = self.count(le)?;
                let parts = (0..n)
                    .map(|_| self.geometry(false).map(|(g, _)| g))
                    .collect::<Result<Vec<_>, _>>()?;
                let wrong = |what: &str| -> BoxError {
                    format!("EWKB: a multi-geometry whose members are not {what}").into()
                };
                match kind {
                    4 => Geometry::MultiPoint(MultiPoint(
                        parts
                            .into_iter()
                            .map(|g| Point::try_from(g).map_err(|_| wrong("points")))
                            .collect::<Result<_, _>>()?,
                    )),
                    5 => Geometry::MultiLineString(MultiLineString(
                        parts
                            .into_iter()
                            .map(|g| LineString::try_from(g).map_err(|_| wrong("lines")))
                            .collect::<Result<_, _>>()?,
                    )),
                    6 => Geometry::MultiPolygon(MultiPolygon(
                        parts
                            .into_iter()
                            .map(|g| Polygon::try_from(g).map_err(|_| wrong("polygons")))
                            .collect::<Result<_, _>>()?,
                    )),
                    _ => Geometry::GeometryCollection(GeometryCollection(parts)),
                }
            }
            k => {
                return Err(format!(
                    "EWKB: geometry type {k} (curves, surfaces…), which geo-types cannot hold"
                )
                .into());
            }
        };
        Ok((g, srid))
    }
}

fn header(kind: u32, srid: Option<i32>, out: &mut BytesMut) {
    out.extend_from_slice(&[1]);
    match srid {
        Some(s) => {
            out.extend_from_slice(&(kind | SRID_FLAG).to_le_bytes());
            out.extend_from_slice(&s.to_le_bytes());
        }
        None => out.extend_from_slice(&kind.to_le_bytes()),
    }
}

fn coords<'a>(cs: impl ExactSizeIterator<Item = &'a Coord<f64>>, out: &mut BytesMut) {
    out.extend_from_slice(&(cs.len() as u32).to_le_bytes());
    for c in cs {
        out.extend_from_slice(&c.x.to_le_bytes());
        out.extend_from_slice(&c.y.to_le_bytes());
    }
}

fn polygon_body(p: &Polygon<f64>, out: &mut BytesMut) {
    out.extend_from_slice(&(1 + p.interiors().len() as u32).to_le_bytes());
    coords(p.exterior().0.iter(), out);
    for r in p.interiors() {
        coords(r.0.iter(), out);
    }
}

/// EWKB, little-endian; the SRID only at the top level.
fn write_geometry(g: &Geometry<f64>, srid: Option<i32>, out: &mut BytesMut) {
    match g {
        Geometry::Point(p) => {
            header(1, srid, out);
            out.extend_from_slice(&p.x().to_le_bytes());
            out.extend_from_slice(&p.y().to_le_bytes());
        }
        Geometry::LineString(l) => {
            header(2, srid, out);
            coords(l.0.iter(), out);
        }
        Geometry::Polygon(p) => {
            header(3, srid, out);
            polygon_body(p, out);
        }
        Geometry::MultiPoint(m) => {
            header(4, srid, out);
            out.extend_from_slice(&(m.0.len() as u32).to_le_bytes());
            for p in &m.0 {
                write_geometry(&Geometry::Point(*p), None, out);
            }
        }
        Geometry::MultiLineString(m) => {
            header(5, srid, out);
            out.extend_from_slice(&(m.0.len() as u32).to_le_bytes());
            for l in &m.0 {
                header(2, None, out);
                coords(l.0.iter(), out);
            }
        }
        Geometry::MultiPolygon(m) => {
            header(6, srid, out);
            out.extend_from_slice(&(m.0.len() as u32).to_le_bytes());
            for p in &m.0 {
                header(3, None, out);
                polygon_body(p, out);
            }
        }
        Geometry::GeometryCollection(c) => {
            header(7, srid, out);
            out.extend_from_slice(&(c.0.len() as u32).to_le_bytes());
            for g in &c.0 {
                write_geometry(g, None, out);
            }
        }
        // No PostGIS counterpart: sent as the polygon or line they are.
        Geometry::Line(l) => write_geometry(&Geometry::LineString(LineString::from(*l)), srid, out),
        Geometry::Rect(r) => write_geometry(&Geometry::Polygon(r.to_polygon()), srid, out),
        Geometry::Triangle(t) => write_geometry(&Geometry::Polygon(t.to_polygon()), srid, out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_types::{line_string, point, polygon};

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn ty() -> Type {
        Type::new(
            "geometry".into(),
            0,
            tokio_postgres::types::Kind::Simple,
            "public".into(),
        )
    }

    #[test]
    fn point_as_postgis_writes_it() {
        // `ST_AsEWKB('SRID=4326;POINT(1 2)')`, PostGIS 3.6.
        let ewkb = "0101000020e6100000000000000000f03f0000000000000040";
        let p = Spatial::<Point<f64>>::from_sql(&ty(), &unhex(ewkb)).unwrap();
        assert_eq!(p, Spatial::with_srid(point!(x: 1.0, y: 2.0), 4326));
        let mut out = BytesMut::new();
        p.to_sql(&ty(), &mut out).unwrap();
        assert_eq!(hex(&out), ewkb);
    }

    #[test]
    fn every_kind_round_trips() {
        let square = polygon![(x: 0., y: 0.), (x: 1., y: 0.), (x: 1., y: 1.), (x: 0., y: 0.)];
        let line = line_string![(x: 0., y: 0.), (x: 2., y: 3.)];
        for g in [
            Geometry::Point(point!(x: -1.5, y: 47.2)),
            Geometry::LineString(line.clone()),
            Geometry::Polygon(square.clone()),
            Geometry::MultiPoint(MultiPoint(vec![point!(x: 1., y: 2.), point!(x: 3., y: 4.)])),
            Geometry::MultiLineString(MultiLineString(vec![line.clone()])),
            Geometry::MultiPolygon(MultiPolygon(vec![square.clone(), square.clone()])),
            Geometry::GeometryCollection(GeometryCollection(vec![
                Geometry::Point(point!(x: 1., y: 2.)),
                Geometry::Polygon(square.clone()),
            ])),
        ] {
            for srid in [None, Some(2154)] {
                let v = Spatial {
                    geometry: g.clone(),
                    srid,
                };
                let mut out = BytesMut::new();
                v.to_sql(&ty(), &mut out).unwrap();
                let back = Spatial::<Geometry<f64>>::from_sql(&ty(), &out).unwrap();
                assert_eq!(back, v);
            }
        }
    }

    #[test]
    fn refusals() {
        let cases = [
            // `SRID=4326;POINT Z (1 2 3)`
            (
                "01010000a0e6100000000000000000f03f00000000000000400000000000000840",
                "Z or M",
            ),
            // `POINT EMPTY`
            ("0101000000000000000000f87f000000000000f87f", "empty point"),
            // A point read as a polygon.
            ("0101000000000000000000f03f0000000000000040", "Polygon"),
            ("010100", "truncated"),
        ];
        for (ewkb, expected) in cases {
            let err = if expected == "Polygon" {
                Spatial::<Polygon<f64>>::from_sql(&ty(), &unhex(ewkb)).unwrap_err()
            } else {
                Spatial::<Geometry<f64>>::from_sql(&ty(), &unhex(ewkb)).unwrap_err()
            };
            assert!(err.to_string().contains(expected), "{ewkb}: {err}");
        }
    }
}
