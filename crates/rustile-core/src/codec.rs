//! Compact binary encoding of [`RenderedFeature`]s, for spilling them to disk between rendering
//! and tile encoding.
//!
//! Layout: tile (`z` byte, `x` and `y` varints), layer byte, geometry, attributes.
//! - Geometry: a kind byte, then counts as varints and coordinates as zigzag varint deltas from
//!   the previous point of the feature (tile coordinates are small, so most take 1–2 bytes).
//! - Attributes: a count, then per attribute the column as a varint and a tagged value.

use std::sync::Arc;

use crate::{ColId, LayerId, RenderedFeature, TileCoord, TileGeom, Value};

const POINTS: u8 = 0;
const LINES: u8 = 1;
const POLYGONS: u8 = 2;

const BOOL_FALSE: u8 = 0;
const BOOL_TRUE: u8 = 1;
const I32: u8 = 2;
const I64: u8 = 3;
const F64: u8 = 4;
const STR: u8 = 5;

/// A malformed encoded feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeError;

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("malformed encoded feature")
    }
}

impl std::error::Error for DecodeError {}

/// Appends the encoding of `feature` to `out`.
pub fn encode_feature(feature: &RenderedFeature, out: &mut Vec<u8>) {
    out.push(feature.tile.z);
    put_varint(out, u64::from(feature.tile.x));
    put_varint(out, u64::from(feature.tile.y));
    out.push(feature.layer.0);

    let mut prev = [0i32; 2];
    match &feature.geom {
        TileGeom::Points(points) => {
            out.push(POINTS);
            put_points(out, points, &mut prev);
        }
        TileGeom::Lines(lines) => {
            out.push(LINES);
            put_len(out, lines.len());
            for line in lines {
                put_points(out, line, &mut prev);
            }
        }
        TileGeom::Polygons(polygons) => {
            out.push(POLYGONS);
            put_len(out, polygons.len());
            for rings in polygons {
                put_len(out, rings.len());
                for ring in rings {
                    put_points(out, ring, &mut prev);
                }
            }
        }
    }

    encode_attrs(&feature.attrs, out);
}

/// Appends the encoding of `attrs`; equal attributes encode to equal bytes, so this also serves
/// as a hashable key.
pub fn encode_attrs(attrs: &[(ColId, Value)], out: &mut Vec<u8>) {
    put_len(out, attrs.len());
    for (col, value) in attrs {
        put_varint(out, u64::from(col.0));
        match value {
            Value::Bool(b) => out.push(if *b { BOOL_TRUE } else { BOOL_FALSE }),
            Value::I32(v) => {
                out.push(I32);
                put_varint(out, zigzag(i64::from(*v)));
            }
            Value::I64(v) => {
                out.push(I64);
                put_varint(out, zigzag(*v));
            }
            Value::F64(v) => {
                out.push(F64);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Value::Str(s) => {
                out.push(STR);
                put_len(out, s.len());
                out.extend_from_slice(s.as_bytes());
            }
        }
    }
}

/// Decodes a feature written by [`encode_feature`].
///
/// # Errors
/// [`DecodeError`] when `data` is truncated or malformed.
pub fn decode_feature(data: &[u8]) -> Result<RenderedFeature, DecodeError> {
    let mut r = Reader { data, pos: 0 };
    let z = r.byte()?;
    let x = u32::try_from(r.varint()?).map_err(|_| DecodeError)?;
    let y = u32::try_from(r.varint()?).map_err(|_| DecodeError)?;
    let layer = LayerId(r.byte()?);

    let mut prev = [0i32; 2];
    let geom = match r.byte()? {
        POINTS => TileGeom::Points(r.points(&mut prev)?),
        LINES => {
            let n = r.len()?;
            let mut lines = Vec::with_capacity(n);
            for _ in 0..n {
                lines.push(r.points(&mut prev)?);
            }
            TileGeom::Lines(lines)
        }
        POLYGONS => {
            let n = r.len()?;
            let mut polygons = Vec::with_capacity(n);
            for _ in 0..n {
                let rings_len = r.len()?;
                let mut rings = Vec::with_capacity(rings_len);
                for _ in 0..rings_len {
                    rings.push(r.points(&mut prev)?);
                }
                polygons.push(rings);
            }
            TileGeom::Polygons(polygons)
        }
        _ => return Err(DecodeError),
    };

    let n = r.len()?;
    let mut attrs = Vec::with_capacity(n);
    for _ in 0..n {
        let col = ColId(u16::try_from(r.varint()?).map_err(|_| DecodeError)?);
        let value = match r.byte()? {
            BOOL_FALSE => Value::Bool(false),
            BOOL_TRUE => Value::Bool(true),
            I32 => Value::I32(i32::try_from(unzigzag(r.varint()?)).map_err(|_| DecodeError)?),
            I64 => Value::I64(unzigzag(r.varint()?)),
            F64 => Value::F64(f64::from_le_bytes(
                r.bytes(8)?.try_into().map_err(|_| DecodeError)?,
            )),
            STR => {
                let len = r.len()?;
                let s = std::str::from_utf8(r.bytes(len)?).map_err(|_| DecodeError)?;
                Value::Str(s.into())
            }
            _ => return Err(DecodeError),
        };
        attrs.push((col, value));
    }
    if r.pos != data.len() {
        return Err(DecodeError);
    }

    Ok(RenderedFeature {
        tile: TileCoord::new(z, x, y),
        layer,
        geom,
        attrs: Arc::from(attrs),
    })
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_len(out: &mut Vec<u8>, len: usize) {
    put_varint(out, len as u64);
}

fn put_points(out: &mut Vec<u8>, points: &[[i32; 2]], prev: &mut [i32; 2]) {
    put_len(out, points.len());
    for p in points {
        put_varint(out, zigzag(i64::from(p[0]) - i64::from(prev[0])));
        put_varint(out, zigzag(i64::from(p[1]) - i64::from(prev[1])));
        *prev = *p;
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8, DecodeError> {
        let b = *self.data.get(self.pos).ok_or(DecodeError)?;
        self.pos += 1;
        Ok(b)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.pos.checked_add(n).ok_or(DecodeError)?;
        let s = self.data.get(self.pos..end).ok_or(DecodeError)?;
        self.pos = end;
        Ok(s)
    }

    fn varint(&mut self) -> Result<u64, DecodeError> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(DecodeError)
    }

    /// A count, bounded by the remaining bytes so corrupt data cannot trigger huge allocations.
    fn len(&mut self) -> Result<usize, DecodeError> {
        let n = usize::try_from(self.varint()?).map_err(|_| DecodeError)?;
        if n > self.data.len() - self.pos {
            return Err(DecodeError);
        }
        Ok(n)
    }

    fn points(&mut self, prev: &mut [i32; 2]) -> Result<Vec<[i32; 2]>, DecodeError> {
        let n = self.len()?;
        let mut points = Vec::with_capacity(n);
        for _ in 0..n {
            let x = i64::from(prev[0]) + unzigzag(self.varint()?);
            let y = i64::from(prev[1]) + unzigzag(self.varint()?);
            let p = [
                i32::try_from(x).map_err(|_| DecodeError)?,
                i32::try_from(y).map_err(|_| DecodeError)?,
            ];
            points.push(p);
            *prev = p;
        }
        Ok(points)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(feature: &RenderedFeature) -> RenderedFeature {
        let mut buf = Vec::new();
        encode_feature(feature, &mut buf);
        decode_feature(&buf).unwrap()
    }

    #[test]
    fn roundtrips_every_geometry_and_value() {
        let attrs: Arc<[(ColId, Value)]> = Arc::from(vec![
            (ColId(0), Value::Bool(true)),
            (ColId(1), Value::Bool(false)),
            (ColId(2), Value::I32(-7)),
            (ColId(3), Value::I64(i64::MIN)),
            (ColId(4), Value::F64(1.5)),
            (ColId(300), Value::Str("Bucureşti".into())),
        ]);
        for geom in [
            TileGeom::Points(vec![[0, 0], [-64, 4160]]),
            TileGeom::Lines(vec![vec![[1, 2], [3, 4]], vec![[4096, -64]]]),
            TileGeom::Polygons(vec![
                vec![
                    vec![[0, 0], [10, 0], [10, 10]],
                    vec![[2, 2], [3, 3], [2, 3]],
                ],
                vec![vec![[i32::MAX, i32::MIN], [0, 0], [1, 1]]],
            ]),
        ] {
            let feature = RenderedFeature {
                tile: TileCoord::new(14, 9_300, 5_900),
                layer: LayerId(25),
                geom,
                attrs: attrs.clone(),
            };
            let back = roundtrip(&feature);
            assert_eq!(back.tile, feature.tile);
            assert_eq!(back.layer, feature.layer);
            assert_eq!(back.geom, feature.geom);
            assert_eq!(back.attrs, feature.attrs);
        }
    }

    #[test]
    fn rejects_truncated_data() {
        let feature = RenderedFeature {
            tile: TileCoord::new(3, 1, 2),
            layer: LayerId(1),
            geom: TileGeom::Lines(vec![vec![[1, 2], [300, 400]]]),
            attrs: Arc::from(vec![(ColId(0), Value::Str("x".into()))]),
        };
        let mut buf = Vec::new();
        encode_feature(&feature, &mut buf);
        for len in 0..buf.len() {
            assert_eq!(decode_feature(&buf[..len]).unwrap_err(), DecodeError);
        }
    }
}
