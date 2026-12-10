//! OSM change files (`.osc`, `.osc.gz`): the elements created, modified and deleted.

use std::collections::HashMap;
use std::io::BufRead;
use std::path::Path;

use anyhow::{Context, Result, bail};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use rustile_osm::{Member, MemberKind, OsmRelation};

use crate::state::WayData;

/// A node's location (`[lon, lat]` in 1e-7 degrees) and tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeData {
    pub(crate) coord: [i32; 2],
    pub(crate) tags: Vec<(String, String)>,
}

/// The new version of each changed element; `None` when it was deleted. Later changes to an
/// element replace earlier ones.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    pub(crate) nodes: HashMap<i64, Option<NodeData>>,
    pub(crate) ways: HashMap<i64, Option<WayData>>,
    pub(crate) relations: HashMap<i64, Option<OsmRelation>>,
}

impl Changes {
    /// Adds the changes of an `.osc` or `.osc.gz` file.
    pub(crate) fn read_file(&mut self, path: &Path) -> Result<()> {
        let file =
            std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let reader: Box<dyn BufRead> = if path.extension().is_some_and(|e| e == "gz") {
            Box::new(std::io::BufReader::new(flate2::read::MultiGzDecoder::new(
                file,
            )))
        } else {
            Box::new(std::io::BufReader::new(file))
        };
        self.read(reader)
            .with_context(|| format!("reading {}", path.display()))
    }

    /// Adds the changes of an `osmChange` document.
    pub(crate) fn read(&mut self, input: impl BufRead) -> Result<()> {
        let mut reader = Reader::from_reader(input);
        let mut buf = Vec::new();
        // The action of the enclosing `create`, `modify` or `delete`.
        let mut deleting = false;
        // The element being read, until its end tag.
        let mut current: Option<Element> = None;
        loop {
            let event = reader.read_event_into(&mut buf)?;
            let (start, empty) = match &event {
                Event::Start(e) => (Some(e), false),
                Event::Empty(e) => (Some(e), true),
                Event::End(e) => {
                    if matches!(e.name().as_ref(), "node" | "way" | "relation")
                        && let Some(element) = current.take()
                    {
                        self.finish(element, deleting);
                    }
                    buf.clear();
                    continue;
                }
                Event::Eof => break,
                _ => {
                    buf.clear();
                    continue;
                }
            };
            let e = start.expect("start or empty");
            match e.name().as_ref() {
                "create" | "modify" => deleting = false,
                "delete" => deleting = true,
                "node" => {
                    let a = attrs(e)?;
                    let coord = match (a.get("lon"), a.get("lat")) {
                        (Some(lon), Some(lat)) => [degrees(lon)?, degrees(lat)?],
                        _ => [0, 0],
                    };
                    current = Some(Element::Node(id(&a)?, coord, Vec::new()));
                }
                "way" => {
                    current = Some(Element::Way(id(&attrs(e)?)?, WayData::default()));
                }
                "relation" => {
                    current = Some(Element::Relation(OsmRelation {
                        id: id(&attrs(e)?)?,
                        tags: Vec::new(),
                        members: Vec::new(),
                    }));
                }
                "tag" => {
                    let mut a = attrs(e)?;
                    let (Some(k), Some(v)) = (a.remove("k"), a.remove("v")) else {
                        bail!("a tag without k or v");
                    };
                    match &mut current {
                        Some(Element::Node(_, _, tags)) => tags.push((k, v)),
                        Some(Element::Way(_, way)) => way.tags.push((k, v)),
                        Some(Element::Relation(rel)) => {
                            rel.tags.push((k.into_boxed_str(), v.into_boxed_str()));
                        }
                        None => {}
                    }
                }
                "nd" => {
                    if let Some(Element::Way(_, way)) = &mut current {
                        let a = attrs(e)?;
                        way.refs.push(
                            a.get("ref")
                                .context("an nd without ref")?
                                .parse()
                                .context("an nd ref")?,
                        );
                    }
                }
                "member" => {
                    if let Some(Element::Relation(rel)) = &mut current {
                        rel.members.push(member(e)?);
                    }
                }
                _ => {}
            }
            // `<node .../>` has no end tag.
            if empty
                && matches!(e.name().as_ref(), "node" | "way" | "relation")
                && let Some(element) = current.take()
            {
                self.finish(element, deleting);
            }
            buf.clear();
        }
        Ok(())
    }

    fn finish(&mut self, element: Element, deleting: bool) {
        match element {
            Element::Node(id, coord, tags) => {
                self.nodes
                    .insert(id, (!deleting).then_some(NodeData { coord, tags }));
            }
            Element::Way(id, way) => {
                self.ways.insert(id, (!deleting).then_some(way));
            }
            Element::Relation(rel) => {
                self.relations.insert(rel.id, (!deleting).then_some(rel));
            }
        }
    }
}

enum Element {
    Node(i64, [i32; 2], Vec<(String, String)>),
    Way(i64, WayData),
    Relation(OsmRelation),
}

fn member(e: &BytesStart<'_>) -> Result<Member> {
    let mut a = attrs(e)?;
    let kind = match a.get("type").map(String::as_str) {
        Some("node") => MemberKind::Node,
        Some("way") => MemberKind::Way,
        Some("relation") => MemberKind::Relation,
        other => bail!("a member of type {other:?}"),
    };
    Ok(Member {
        kind,
        id: a
            .get("ref")
            .context("a member without ref")?
            .parse()
            .context("a member ref")?,
        role: a.remove("role").unwrap_or_default().into_boxed_str(),
    })
}

fn attrs(e: &BytesStart<'_>) -> Result<HashMap<String, String>> {
    e.attributes()
        .map(|a| {
            let a = a?;
            Ok((
                a.key.as_ref().to_owned(),
                // OSM writes XML 1.0 (`&#10;` escapes stay newlines).
                a.normalized_value(XmlVersion::Implicit1_0)?.into_owned(),
            ))
        })
        .collect()
}

fn id(a: &HashMap<String, String>) -> Result<i64> {
    a.get("id")
        .context("an element without id")?
        .parse()
        .context("an element id")
}

/// Degrees as 1e-7 degrees, as in PBF files.
fn degrees(v: &str) -> Result<i32> {
    let d: f64 = v.parse().with_context(|| format!("coordinate {v:?}"))?;
    Ok((d * 1e7).round() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OSC: &str = r#"<?xml version='1.0' encoding='UTF-8'?>
<osmChange version="0.6" generator="test">
  <modify>
    <node id="1" version="2" lat="45.5" lon="25.25">
      <tag k="amenity" v="cafe"/>
      <tag k="name" v="Caf&#233; &amp; Co"/>
    </node>
    <node id="2" version="3" lat="-1.0000001" lon="2"/>
    <way id="10" version="4">
      <nd ref="1"/>
      <nd ref="2"/>
      <tag k="highway" v="residential"/>
    </way>
  </modify>
  <create>
    <relation id="100" version="1">
      <member type="way" ref="10" role="outer"/>
      <member type="node" ref="1" role=""/>
      <tag k="type" v="multipolygon"/>
    </relation>
  </create>
  <delete>
    <node id="3" version="5"/>
    <way id="11" version="2"/>
  </delete>
  <modify>
    <node id="2" version="4" lat="1" lon="2"/>
  </modify>
</osmChange>"#;

    #[test]
    fn reads_an_osm_change() {
        let mut changes = Changes::default();
        changes.read(OSC.as_bytes()).unwrap();
        let cafe = changes.nodes[&1].as_ref().unwrap();
        assert_eq!(cafe.coord, [252_500_000, 455_000_000]);
        assert_eq!(cafe.tags[1], ("name".to_owned(), "Café & Co".to_owned()));
        // The later change wins.
        assert_eq!(
            changes.nodes[&2].as_ref().unwrap().coord,
            [20_000_000, 10_000_000]
        );
        assert_eq!(changes.nodes[&3], None);
        let way = changes.ways[&10].as_ref().unwrap();
        assert_eq!(way.refs, [1, 2]);
        assert_eq!(way.tags, [("highway".to_owned(), "residential".to_owned())]);
        assert_eq!(changes.ways[&11], None);
        let rel = changes.relations[&100].as_ref().unwrap();
        assert_eq!(rel.members.len(), 2);
        assert_eq!(
            (rel.members[0].kind, rel.members[0].id),
            (MemberKind::Way, 10)
        );
        assert_eq!(&*rel.members[0].role, "outer");
        assert_eq!(
            changes.nodes.len() + changes.ways.len() + changes.relations.len(),
            6
        );
    }
}
