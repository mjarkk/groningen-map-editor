use std::collections::HashMap;
use std::fmt::Write;

use anyhow::{Context, Result, bail};
use glam::Vec3;

use crate::model::{COLLISION_DETAIL, Part, Shape, Vertex, pack_normal, unpack_normal};

/// Text between `open` and `close`, and what follows.
fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<(&'a str, &'a str)> {
    let from = s.find(open)? + open.len();
    let to = from + s[from..].find(close)?;
    Some((&s[from..to], &s[to + close.len()..]))
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let at = tag.find(&format!("{name}=\""))? + name.len() + 2;
    tag[at..].split('"').next()
}

fn numbers(s: &str) -> Result<Vec<f32>> {
    s.split_ascii_whitespace()
        .map(|n| n.parse().with_context(|| format!("not a number: {n}")))
        .collect()
}

fn detail_of(node: &str) -> i32 {
    if node.starts_with("Colmesh") {
        return COLLISION_DETAIL;
    }
    let digits = node.bytes().rev().take_while(u8::is_ascii_digit).count();
    node[node.len() - digits..].parse().unwrap_or(2)
}

/// Reads the Collada layout of the Groningen exporter: positions, normals and texture coordinates share one index.
pub fn read(name: &str, text: &str) -> Result<Shape> {
    let mut node_of: HashMap<&str, &str> = HashMap::new();
    let scene = text
        .find("<library_visual_scenes>")
        .map_or("", |at| &text[at..]);
    let (mut collision_node, mut billboard) = (false, None);
    let mut open = "";
    for tag in scene.split('<').skip(1) {
        if tag.starts_with("node ") {
            open = attribute(tag, "id").unwrap_or("");
            collision_node |= open.starts_with("collision-");
            if open.starts_with("bb_") {
                billboard = Some(open.to_owned());
            }
        } else if tag.starts_with("instance_geometry ") {
            let id = attribute(tag, "url")
                .context("geometry without url")?
                .trim_start_matches('#');
            node_of.insert(id, open);
        }
    }
    let (mut vertices, mut indices, mut parts) = (vec![], vec![], vec![]);
    let mut rest = text;
    while let Some((geometry, after)) = between(rest, "<geometry ", "</geometry>") {
        rest = after;
        let id = attribute(geometry, "id").context("geometry without id")?;
        let mut arrays = vec![];
        let mut tail = geometry;
        while let Some((array, after)) = between(tail, "<float_array ", "</float_array>") {
            tail = after;
            arrays.push(numbers(
                &array[array.find('>').context("broken float_array")? + 1..],
            )?);
        }
        let [p, n, t] = &arrays[..] else {
            bail!("{name}: {id} has {} arrays instead of 3", arrays.len())
        };
        let first_vertex = vertices.len() as u32;
        let count = p.len() / 3;
        if n.len() != p.len() || t.len() != count * 2 {
            bail!("{name}: {id} has arrays of different lengths");
        }
        vertices.extend((0..count).map(|i| Vertex {
            pos: [p[i * 3], p[i * 3 + 1], p[i * 3 + 2]],
            normal: pack_normal(Vec3::from_slice(&n[i * 3..])),
            uv: [t[i * 2], t[i * 2 + 1]],
        }));
        let node = *node_of
            .get(id)
            .with_context(|| format!("{name}: {id} is not placed"))?;
        while let Some((triangles, after)) = between(tail, "<triangles ", "</triangles>") {
            tail = after;
            let first_index = indices.len() as u32;
            let (list, _) = between(triangles, "<p>", "</p>").context("triangles without list")?;
            for i in list.split_ascii_whitespace() {
                let i: u32 = i.parse()?;
                if i as usize >= count {
                    bail!("{name}: vertex {i} of {count}");
                }
                indices.push(i);
            }
            parts.push(Part {
                node: node.to_owned(),
                detail: detail_of(node),
                material: attribute(triangles, "material").unwrap_or("").to_owned(),
                first_vertex,
                vertex_count: count as u32,
                first_index,
                index_count: indices.len() as u32 - first_index,
            });
        }
    }
    Ok(Shape::new(
        name.into(),
        parts,
        vertices,
        indices,
        collision_node,
        billboard,
        None,
    ))
}

pub fn write(shape: &Shape) -> String {
    let (vertices, indices) = (shape.vertices(), shape.indices());
    let mut out = String::with_capacity(vertices.len() * 60 + indices.len() * 6 + 4000);
    out.push_str(concat!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n",
        "<COLLADA xmlns=\"http://www.collada.org/2005/11/COLLADASchema\" version=\"1.4.1\">",
        "<asset><contributor><authoring_tool>groningen-map-editor</authoring_tool></contributor>",
        "<unit name=\"meter\" meter=\"1\"/><up_axis>Z_UP</up_axis></asset><library_effects>"
    ));
    let materials = shape.materials();
    for m in &materials {
        write!(out, "<effect id=\"{m}-fx\"><profile_COMMON><technique sid=\"common\"><lambert><diffuse><color>0.8 0.8 0.8 1</color></diffuse></lambert></technique></profile_COMMON></effect>").unwrap();
    }
    out.push_str("</library_effects><library_materials>");
    for m in &materials {
        write!(
            out,
            "<material id=\"{m}\" name=\"{m}\"><instance_effect url=\"#{m}-fx\"/></material>"
        )
        .unwrap();
    }
    out.push_str("</library_materials><library_geometries>");
    let nodes: Vec<&[Part]> = shape
        .parts
        .chunk_by(|a, b| a.node == b.node && a.first_vertex == b.first_vertex)
        .collect();
    for (g, parts) in nodes.iter().enumerate() {
        let from = parts[0].first_vertex as usize;
        let own = &vertices[from..from + parts[0].vertex_count as usize];
        write!(out, "<geometry id=\"g{g}\" name=\"g{g}\"><mesh>").unwrap();
        source(
            &mut out,
            g,
            'p',
            &["X", "Y", "Z"],
            own.len(),
            own.iter().flat_map(|v| v.pos.map(|x| x + 0.0)),
        );
        let normals = own.iter().flat_map(|v| {
            unpack_normal(v.normal)
                .to_array()
                .map(|x| (x * 1e4).round() / 1e4 + 0.0)
        });
        source(&mut out, g, 'n', &["X", "Y", "Z"], own.len(), normals);
        source(
            &mut out,
            g,
            't',
            &["S", "T"],
            own.len(),
            own.iter().flat_map(|v| v.uv.map(|x| x + 0.0)),
        );
        write!(
            out,
            "<vertices id=\"g{g}-v\"><input semantic=\"POSITION\" source=\"#g{g}-p\"/></vertices>"
        )
        .unwrap();
        for p in *parts {
            write!(out, "<triangles material=\"{}\" count=\"{}\"><input semantic=\"VERTEX\" source=\"#g{g}-v\" offset=\"0\"/><input semantic=\"NORMAL\" source=\"#g{g}-n\" offset=\"0\"/><input semantic=\"TEXCOORD\" source=\"#g{g}-t\" offset=\"0\" set=\"0\"/><p>", p.material, p.index_count / 3).unwrap();
            for i in &indices[p.first_index as usize..(p.first_index + p.index_count) as usize] {
                write!(out, "{i} ").unwrap();
            }
            out.push_str("</p></triangles>");
        }
        out.push_str("</mesh></geometry>");
    }
    out.push_str("</library_geometries><library_visual_scenes><visual_scene id=\"Scene\" name=\"Scene\"><node id=\"base00\" name=\"base00\" type=\"NODE\">");
    if shape.collision_node {
        out.push_str("<node id=\"collision-1\" name=\"collision-1\" type=\"NODE\"/>");
    }
    if let Some(b) = &shape.billboard {
        write!(out, "<node id=\"{b}\" name=\"{b}\" type=\"NODE\"><matrix sid=\"transform\">1 0 0 0 0 1 0 0 0 0 1 0 0 0 0 1</matrix></node>").unwrap();
    }
    out.push_str("<node id=\"start01\" name=\"start01\" type=\"NODE\">");
    for (g, parts) in nodes.iter().enumerate() {
        let n = &parts[0].node;
        write!(out, "<node id=\"{n}\" name=\"{n}\" type=\"NODE\"><instance_geometry url=\"#g{g}\"><bind_material><technique_common>").unwrap();
        for p in *parts {
            let m = &p.material;
            write!(out, "<instance_material symbol=\"{m}\" target=\"#{m}\"/>").unwrap();
        }
        out.push_str("</technique_common></bind_material></instance_geometry></node>");
    }
    out.push_str("</node></node></visual_scene></library_visual_scenes><scene><instance_visual_scene url=\"#Scene\"/></scene></COLLADA>\n");
    out
}

fn source(
    out: &mut String,
    g: usize,
    kind: char,
    axes: &[&str],
    count: usize,
    values: impl Iterator<Item = f32>,
) {
    let stride = axes.len();
    write!(
        out,
        "<source id=\"g{g}-{kind}\"><float_array id=\"g{g}-{kind}a\" count=\"{}\">",
        count * stride
    )
    .unwrap();
    for v in values {
        write!(out, "{v} ").unwrap();
    }
    write!(out, "</float_array><technique_common><accessor source=\"#g{g}-{kind}a\" count=\"{count}\" stride=\"{stride}\">").unwrap();
    for a in axes {
        write!(out, "<param name=\"{a}\" type=\"float\"/>").unwrap();
    }
    out.push_str("</accessor></technique_common></source>");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_shape_reads_back_the_same() {
        let vertices: Vec<Vertex> = (0..6)
            .map(|i| Vertex {
                pos: [i as f32 * 1.1, -2390.1234, 0.0],
                normal: pack_normal(Vec3::new(0.6, 0.0, 0.8)),
                uv: [0.25, i as f32 / 7.0],
            })
            .collect();
        let part = |node: &str, detail, first_vertex, first_index| Part {
            node: node.into(),
            detail,
            material: "grn_x".into(),
            first_vertex,
            vertex_count: 3,
            first_index,
            index_count: 3,
        };
        let parts = vec![
            part("wall_a825", 825, 0, 0),
            part("Colmesh-1", COLLISION_DETAIL, 3, 3),
        ];
        let s = Shape::new(
            "s".into(),
            parts,
            vertices,
            vec![0, 1, 2, 2, 1, 0],
            true,
            Some("bb_autobillboard40".into()),
            None,
        );
        let back = read("s", &write(&s)).unwrap();
        assert_eq!(back.vertices(), s.vertices());
        assert_eq!(back.indices(), s.indices());
        assert_eq!(back.parts, s.parts);
        assert_eq!((back.collision_node, &back.billboard), (true, &s.billboard));
    }
}
