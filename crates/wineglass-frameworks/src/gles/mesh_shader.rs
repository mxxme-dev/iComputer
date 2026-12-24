//! Semantic lowering for affine ES 1.00 mesh shaders.
use std::collections::HashMap;

#[derive(Clone, Copy, Debug)]
pub(super) enum PositionLayout {
    Vec4,
    Vec3 { w: f32 },
    Vec2 { z: f32, w: f32 },
}

impl PositionLayout {
    pub(super) fn expand(self, [x, y, z, w]: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Vec4 => [x, y, z, w],
            Self::Vec3 { w } => [x, y, z, w],
            Self::Vec2 { z, w } => [x, y, z, w],
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum MeshColor {
    White,
    Attribute(usize),
    AttributeTint {
        slot: usize,
        divisor: f32,
        tint: String,
    },
    Uniform(String),
}

#[derive(Clone, Debug)]
pub(super) struct MeshTexture {
    pub(super) uv: usize,
    pub(super) sampler: String,
}

#[derive(Clone, Debug)]
pub(super) struct MeshPlan {
    pub(super) deform: Option<DeformPlan>,
    pub(super) position: usize,
    pub(super) layout: PositionLayout,
    pub(super) color: MeshColor,
    pub(super) texture: Option<MeshTexture>,
    pub(super) matrix: Option<String>,
    pub(super) matrix_tail: Vec<String>,
    pub(super) locations: HashMap<String, usize>,
}
#[derive(Clone, Debug)]
pub(super) enum DeformPlan {
    Extrude {
        bottom: String,
        upper: bool,
        shade: bool,
    },
    Ribbon {
        height: String,
        scale: String,
        width: String,
        black: bool,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum DeformDraw {
    Extrude {
        bottom: f32,
        upper: bool,
        shade: bool,
    },
    Ribbon {
        height: f32,
        scale: f32,
        width: f32,
        black: bool,
    },
}

impl DeformDraw {
    // Deformation and UV interpolation are evaluated from the actual
    // attribute and uniforms. Nonlinear fragment lighting is currently
    // approximated by per-vertex modulation in the retained RGBA pipeline.
    pub(super) fn vertex(self, p: [f32; 4], uv: [f32; 2]) -> ([f32; 4], [f32; 2], [f32; 4]) {
        match self {
            Self::Extrude {
                bottom,
                upper,
                shade,
            } => {
                let d = (p[1] - bottom) * p[2];
                let d = if upper { d.min(0.) } else { d.max(0.) };
                let z = (d / 20.).abs();
                let light = if !shade {
                    1.
                } else if upper {
                    (1.75 - z * 0.5).max(0.75)
                } else {
                    (0.7 + (z * 12.).clamp(0., 1.) * 0.4) * (1.6 - z * 0.7)
                };
                (
                    [p[0], p[1] - d, 0., 1.],
                    [uv[0], uv[1] - d / 10.],
                    [light; 4],
                )
            }
            Self::Ribbon {
                height,
                scale,
                width,
                black,
            } => {
                let d = 0.4 * scale + p[2] * (-0.7 * scale - 0.4 * scale);
                (
                    [p[0], p[1] + d + height, 0., 1.],
                    [uv[0] * width / scale, p[2]],
                    if black { [0., 0., 0., 1.] } else { [1.; 4] },
                )
            }
        }
    }
}

// Bounded lowering for a common textured height-field extrusion and
// an interpolated ribbon. Match complete expressions, not app identity.
fn lower_deform(v: &str, f: &str, bindings: &HashMap<u32, String>) -> Option<MeshPlan> {
    let v = active_es100(v)?;
    let f = active_es100(f)?;
    let mut vt = tokens(&v);
    let ft = tokens(&f);
    let main = vt
        .windows(5)
        .position(|w| w == ["void", "main", "(", ")", "{"])?;
    let helper = vt[..main]
        .iter()
        .rposition(|t| *t == "float")
        .and_then(|_| {
            vt[..main]
                .windows(3)
                .rposition(|w| w[0] == "float" && w[2] == "(")
        });
    let interpolation = if let Some(i) = helper {
        let h = &vt[i..main];
        let ["float", fun, "(", "float", t, ",", "float", a, ",", "float", b, ")", "{", "return", r1, "+", r2, "*", "(", r3, "-", r4, ")", ";", "}"] =
            h
        else {
            return None;
        };
        if r1 != a || r2 != t || r3 != b || r4 != a {
            return None;
        }
        let fun = *fun;
        vt.drain(i..main);
        Some(fun)
    } else {
        None
    };
    // Parse float locals with the same statement grammar as assignments,
    // preserving their declarations separately from actual output writes.
    let parse_local = |t: &mut Vec<&str>| {
        let start = t
            .windows(5)
            .position(|w| w == ["void", "main", "(", ")", "{"])?
            + 5;
        let mut i = start;
        while i < t.len() && t[i] != "}" {
            if t[i] == "float" && t.get(i + 2) == Some(&"=") {
                t.remove(i);
            }
            i += t[i..].iter().position(|v| *v == ";")? + 1;
        }
        Some(())
    };
    parse_local(&mut vt)?;
    let mut ft = ft;
    parse_local(&mut ft)?;
    let vs = parse(&vt)?;
    let fs = parse(&ft)?;
    let [matrix, "*", "vec4", "(", px, ",", py, op, local, rest @ ..] =
        vs.assignments.get("gl_Position")?.as_slice()
    else {
        return None;
    };
    if vs.uniforms.get(matrix) != Some(&"mat4") {
        return None;
    }
    let p = px.strip_suffix(".x")?;
    if py.strip_suffix(".y") != Some(p) || vs.attrs.get(p) != Some(&"vec4") {
        return None;
    }
    let posy = format!("{p}.y");
    let posz = format!("{p}.z");
    let fx = fs.assignments.get("gl_FragColor")?;
    let ["texture2D", "(", sampler, ",", coord, ")", tail @ ..] = fx.as_slice() else {
        return None;
    };
    if fs.uniforms.get(sampler) != Some(&"sampler2D")
        || fs.vary.get(coord) != Some(&"vec2")
        || vs.vary.get(coord) != Some(&"vec2")
    {
        return None;
    }
    let vx = format!("{coord}.x");
    let vy = format!("{coord}.y");
    let ux = vs.assignments.get(vx.as_str())?;
    let uy = vs.assignments.get(vy.as_str())?;
    let u = ux.first()?.strip_suffix(".x")?;
    if vs.attrs.get(u) != Some(&"vec2") {
        return None;
    }
    let texy = format!("{u}.y");
    let scalar = vs.assignments.get(local)?;
    let (deform, color) = if *op == "-" && rest == [",", "0.0", ",", "1.0", ")"] {
        let [clamp, "(", "(", y, "-", bottom, ")", "*", z, ",", "0.0", ")"] = scalar.as_slice()
        else {
            return None;
        };
        if !matches!(*clamp, "max" | "min")
            || *y != posy
            || *z != posz
            || vs.uniforms.get(bottom) != Some(&"float")
            || ux.len() != 1
            || uy.as_slice() != [texy.as_str(), "-", local, "/", "10.0"]
        {
            return None;
        }
        let upper = *clamp == "min";
        let mut shade = false;
        let mut depth_name = None;
        let mut color = MeshColor::White;
        if !tail.is_empty() {
            if upper {
                let ["*", "max", "(", "1.75", "-", depth, "*", "0.5", ",", "0.75", ")"] = tail
                else {
                    return None;
                };
                if vs.assignments.get(depth)?.as_slice() != ["abs", "(", local, "/", "20.0", ")"]
                    || vs.vary.get(depth) != Some(&"float")
                    || fs.vary.get(depth) != Some(&"float")
                {
                    return None;
                }
                depth_name = Some(*depth);
                if fs.assignments.len() != 1 {
                    return None;
                }
            } else {
                let ["*", mul, extra @ ..] = tail else {
                    return None;
                };
                let ["(", "0.7", "+", "clamp", "(", depth, "*", "12.0", ",", "0.0", ",", "1.0", ")", "*", "0.4", ")", "*", "(", "1.6", "-", depth2, "*", "0.7", ")"] =
                    fs.assignments.get(mul)?.as_slice()
                else {
                    return None;
                };
                if depth != depth2
                    || vs.assignments.get(depth)?.as_slice() != [local, "/", "20.0"]
                    || fs.assignments.len() != 2
                    || vs.vary.get(depth) != Some(&"float")
                    || fs.vary.get(depth) != Some(&"float")
                {
                    return None;
                }
                depth_name = Some(*depth);
                if let ["*", name] = extra {
                    if fs.uniforms.get(name) != Some(&"vec4") {
                        return None;
                    }
                    color = MeshColor::Uniform((*name).into());
                } else if !extra.is_empty() {
                    return None;
                }
            }
            shade = true;
        } else if fs.assignments.len() != 1 {
            return None;
        }
        if shade && vs.assignments.len() != 5 {
            return None;
        }
        if !shade && vs.assignments.len() != 4 {
            return None;
        }
        if shade && depth_name.is_none() {
            return None;
        }
        (
            DeformPlan::Extrude {
                bottom: (*bottom).into(),
                upper,
                shade,
            },
            color,
        )
    } else if *op == "+" {
        let ["+", height, ",", "0.0", ",", "1.0", ")"] = rest else {
            return None;
        };
        let [fun, "(", z, ",", "0.4", "*", scale, ",", "-", "0.7", "*", scale2, ")"] =
            scalar.as_slice()
        else {
            return None;
        };
        if Some(*fun) != interpolation
            || *z != posz
            || scale != scale2
            || vs.uniforms.get(height) != Some(&"float")
            || vs.uniforms.get(scale) != Some(&"float")
        {
            return None;
        }
        let [_, "*", width, "/", scale3] = ux.as_slice() else {
            return None;
        };
        if scale3 != scale
            || vs.uniforms.get(width) != Some(&"float")
            || uy.as_slice() != [posz.as_str()]
            || !tail.is_empty()
        {
            return None;
        }
        let black = fs.assignments.len() == 4
            && (0..3).all(|i| {
                fs.assignments
                    .get(format!("gl_FragColor[{i}]").as_str())
                    .is_some_and(|rhs| rhs.as_slice() == ["0.0"])
            });
        // Plain textured ribbon is exact; unrecognized fragment operations
        // are refused (including array-component writes not in the parser).
        if (fs.assignments.len() != 1 && !black) || vs.assignments.len() != 4 {
            return None;
        }
        (
            DeformPlan::Ribbon {
                height: (*height).into(),
                scale: (*scale).into(),
                width: (*width).into(),
                black,
            },
            MeshColor::White,
        )
    } else {
        return None;
    };
    let locations = attribute_locations(&vs, bindings, [Some(p), None, Some(u)]).ok()?;
    Some(MeshPlan {
        deform: Some(deform),
        position: *locations.get(p)?,
        layout: PositionLayout::Vec4,
        color,
        texture: Some(MeshTexture {
            uv: *locations.get(u)?,
            sampler: (*sampler).into(),
        }),
        matrix: Some((*matrix).into()),
        matrix_tail: vec![],
        locations: locations
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    })
}

fn active_es100(mut s: &str) -> Option<String> {
    if !s.is_ascii() {
        return None;
    }
    let mut clean = String::with_capacity(s.len());
    while !s.is_empty() {
        if let Some(t) = s.strip_prefix("//") {
            s = t.find('\n').map_or("", |i| &t[i..]);
        } else if let Some(t) = s.strip_prefix("/*") {
            let (comment, tail) = t.split_once("*/")?;
            clean.push(' ');
            clean.extend(comment.bytes().filter(|&b| b == b'\n').map(|_| '\n'));
            s = tail;
        } else {
            clean.push(s.as_bytes()[0] as char);
            s = &s[1..];
        }
    }
    let mut out = String::new();
    let mut live = true;
    let mut branches = Vec::<(bool, bool, bool)>::new();
    for line in clean.lines() {
        let line = line.trim();
        if let Some(directive) = line.strip_prefix('#') {
            let words: String = directive
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .collect();
            match words.as_str() {
                "version100" if branches.is_empty() => {}
                "ifdefGL_ES" | "ifndefGL_ES" | "ifdefined(GL_ES)" | "if!defined(GL_ES)" => {
                    let yes = matches!(words.as_str(), "ifdefGL_ES" | "ifdefined(GL_ES)");
                    if branches.len() >= 16 {
                        return None;
                    }
                    branches.push((live, yes, false));
                    live &= yes;
                }
                _ if words.starts_with("ifdefined(") && words.ends_with(')') => {
                    let name = &words[10..words.len() - 1];
                    // No user macros can be defined in this bounded subset.
                    // Do not guess reserved implementation macros.
                    if name.is_empty()
                        || name.starts_with("GL_")
                        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        || branches.len() >= 16
                    {
                        return None;
                    }
                    branches.push((live, false, false));
                    live = false;
                }
                "else" => {
                    let (parent, yes, seen) = branches.last_mut()?;
                    if *seen {
                        return None;
                    }
                    *seen = true;
                    live = *parent && !*yes;
                }
                "endif" => {
                    live = branches.pop()?.0;
                }
                _ => return None,
            }
        } else if live {
            out.push_str(line);
            out.push('\n');
        }
    }
    branches.is_empty().then_some(out)
}

fn tokens(mut s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start();
        if s.is_empty() {
            return out;
        }
        let count = s
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.'))
            .count()
            .max(1);
        let (token, tail) = s.split_at(count);
        out.push(token);
        s = tail;
    }
}

#[derive(Default)]
struct Stage<'a> {
    attrs: HashMap<&'a str, &'a str>,
    attribute_order: Vec<&'a str>,
    vary: HashMap<&'a str, &'a str>,
    uniforms: HashMap<&'a str, &'a str>,
    assignments: HashMap<&'a str, Vec<&'a str>>,
}

fn parse<'a>(mut t: &[&'a str]) -> Option<Stage<'a>> {
    let mut stage = Stage::default();
    let precision = |v: &str| matches!(v, "lowp" | "mediump" | "highp");
    while t.first().copied()? != "void" {
        let i = t.iter().position(|&x| x == ";")?;
        let (decl, tail) = t.split_at(i);
        t = &tail[1..];
        if matches!(decl,["precision",p,_] if precision(p)) {
            continue;
        }
        let (class, ty, name) = match decl {
            [class, ty, name] => (*class, *ty, *name),
            [class, p, ty, name] if precision(p) => (*class, *ty, *name),
            _ => return None,
        };
        if class == "attribute" {
            stage.attribute_order.push(name);
        }
        let table = match class {
            "attribute" => &mut stage.attrs,
            "varying" => &mut stage.vary,
            "uniform" => &mut stage.uniforms,
            _ => return None,
        };
        if table.insert(name, ty).is_some() {
            return None;
        }
    }
    t = t.strip_prefix(&["void", "main", "(", ")", "{"])?;
    while t != ["}"] {
        let i = t.iter().position(|&x| x == ";")?;
        let (stmt, tail) = t.split_at(i);
        let [lhs, "=", rhs @ ..] = stmt else {
            return None;
        };
        if rhs.is_empty() || stage.assignments.insert(*lhs, rhs.to_vec()).is_some() {
            return None;
        }
        t = &tail[1..];
    }
    Some(stage)
}

#[derive(Clone, Copy)]
enum VaryingInput<'a> {
    Attribute(&'a str),
    AttributeTint(&'a str, f32, &'a str),
    Uniform(&'a str),
}

fn attribute_locations<'a>(
    vs: &Stage<'a>,
    bindings: &HashMap<u32, String>,
    active: [Option<&'a str>; 3],
) -> Result<HashMap<&'a str, usize>, &'static str> {
    let mut occupied = [false; super::vertex_attributes::MAX_ATTRS];
    let mut locations = HashMap::new();
    for (&slot, name) in bindings {
        if let Some(name) = active.into_iter().flatten().find(|&v| v == name) {
            let Some(used) = occupied.get_mut(slot as usize) else {
                return Err("active attribute binding is out of range");
            };
            if *used || locations.insert(name, slot as usize).is_some() {
                return Err("conflicting active attribute bindings");
            }
            *used = true;
        }
    }
    // Explicit locations for inactive names do not affect the linked shader.
    // Allocate unbound active inputs in declaration order, at the lowest free slot.
    for &name in &vs.attribute_order {
        if active.contains(&Some(name)) && !locations.contains_key(name) {
            let Some(slot) = occupied.iter().position(|used| !*used) else {
                return Err("not enough locations for active vertex attributes");
            };
            occupied[slot] = true;
            locations.insert(name, slot);
        }
    }
    Ok(locations)
}

pub(super) fn lower(
    vertex: &str,
    fragment: &str,
    attrs: &HashMap<u32, String>,
) -> Result<MeshPlan, &'static str> {
    if let Some(plan) = lower_deform(vertex, fragment, attrs) {
        return Ok(plan);
    }
    let vs = active_es100(vertex).ok_or("unsupported vertex preprocessing")?;
    let fs = active_es100(fragment).ok_or("unsupported fragment preprocessing")?;
    let vs = parse(&tokens(&vs)).ok_or("unsupported vertex shader statements or declarations")?;
    let fs = parse(&tokens(&fs)).ok_or("unsupported fragment shader statements or declarations")?;
    let position_expr = vs
        .assignments
        .get("gl_Position")
        .ok_or("vertex shader has no gl_Position assignment")?;
    let mut matrix_tail = Vec::new();
    let (matrix, position_expr) = match position_expr.as_slice() {
        ["(", rest @ ..] => {
            let close = rest
                .iter()
                .position(|v| *v == ")")
                .ok_or("unclosed matrix expression")?;
            let chain = &rest[..close];
            let rhs = rest
                .get(close + 1..)
                .and_then(|r| r.strip_prefix(&["*"]))
                .ok_or("unsupported matrix expression")?;
            if chain.is_empty()
                || chain.len() % 2 != 1
                || chain.len() > 15
                || !chain.iter().enumerate().all(|(i, v)| {
                    if i % 2 == 0 {
                        vs.uniforms.get(v) == Some(&"mat4")
                    } else {
                        *v == "*"
                    }
                })
            {
                return Err("unsupported matrix chain");
            }
            matrix_tail.extend(chain.iter().skip(2).step_by(2).map(|s| s.to_string()));
            (Some(chain[0].to_owned()), rhs)
        }
        [matrix, "*", rhs @ ..] if vs.uniforms.get(matrix) == Some(&"mat4") => {
            (Some((*matrix).into()), rhs)
        }
        rhs => (None, rhs),
    };
    let finite = |literal: &str| literal.parse::<f32>().ok().filter(|v| v.is_finite());
    let (position, layout) = match position_expr {
        [p] if vs.attrs.get(p) == Some(&"vec4") => (*p, PositionLayout::Vec4),
        ["vec4", "(", p, ",", w, ")"] if vs.attrs.get(p) == Some(&"vec3") => (
            *p,
            PositionLayout::Vec3 {
                w: finite(w).ok_or("unsupported clip-space w expression")?,
            },
        ),
        ["vec4", "(", p, ",", z, ",", w, ")"] if vs.attrs.get(p) == Some(&"vec2") => (
            *p,
            PositionLayout::Vec2 {
                z: finite(z).ok_or("unsupported clip-space z expression")?,
                w: finite(w).ok_or("unsupported clip-space w expression")?,
            },
        ),
        _ => return Err("unsupported position expression (expected attribute with optional mat4)"),
    };
    // Validate all extra vertex outputs even when the fragment stage doesn't
    // read them. A uniform copied to each vertex remains uniform after interpolation.
    let varying_input = |name: &str, ty: &str| {
        let rhs = vs.assignments.get(name)?.as_slice();
        if vs.vary.get(name).copied() != Some(ty) {
            return None;
        }
        match rhs {
            [input] | ["(", input, ")"] => {
                if vs.attrs.get(*input).copied() == Some(ty) {
                    Some(VaryingInput::Attribute(input))
                } else if vs.uniforms.get(*input).copied() == Some(ty) {
                    Some(VaryingInput::Uniform(input))
                } else {
                    None
                }
            }
            ["(", attr, "/", div, ")", "*", "(", tint, ")"]
                if ty == "vec4"
                    && vs.attrs.get(attr) == Some(&"vec4")
                    && vs.uniforms.get(tint) == Some(&"vec4") =>
            {
                let d = finite(div)?;
                (d > 0.).then_some(VaryingInput::AttributeTint(attr, d, tint))
            }
            _ => None,
        }
    };
    let uv4_input = |name: &str| {
        if vs.vary.get(name) != Some(&"vec4") {
            return None;
        }
        let Some(rhs) = vs.assignments.get(name) else {
            // Equivalent component-wise construction used by sprite shaders.
            let xy = format!("{name}.xy");
            let z = format!("{name}.z");
            let w = format!("{name}.w");
            let [attr] = vs.assignments.get(xy.as_str())?.as_slice() else {
                return None;
            };
            let [a] = vs.assignments.get(z.as_str())?.as_slice() else {
                return None;
            };
            let [b] = vs.assignments.get(w.as_str())?.as_slice() else {
                return None;
            };
            return (vs.attrs.get(attr) == Some(&"vec2")
                && finite(a) == Some(0.)
                && finite(b) == Some(0.))
            .then_some(*attr);
        };
        let ["vec4", "(", x, ",", y, ",", z, ",", w, ")"] = rhs.as_slice() else {
            return None;
        };
        let attr = x.strip_suffix(".x")?;
        if y.strip_suffix(".y") != Some(attr)
            || vs.attrs.get(attr) != Some(&"vec2")
            || finite(z) != Some(0.)
            || finite(w) != Some(0.)
        {
            return None;
        }
        Some(attr)
    };
    for (&name, rhs) in &vs.assignments {
        match name {
            "gl_Position" => {}
            // All retained primitives are triangles. A point size has no
            // effect on them; accept only a simple well-typed assignment.
            "gl_PointSize" => match rhs.as_slice() {
                [size] if vs.uniforms.get(size) == Some(&"float") || finite(size).is_some() => {}
                _ => return Err("unsupported point-size expression"),
            },
            _ if vs
                .vary
                .get(name)
                .is_some_and(|ty| varying_input(name, ty).is_some()) => {}
            _ if uv4_input(name).is_some() => {}
            _ if name.rsplit_once('.').is_some_and(|(base, suffix)| {
                matches!(suffix, "xy" | "z" | "w")
                    && !vs.assignments.contains_key(base)
                    && uv4_input(base).is_some()
            }) => {}
            _ => return Err("unsupported vertex varying assignment"),
        }
    }
    let linked_input = |name: &str, ty: &str| {
        if fs.vary.get(name).copied() != Some(ty) {
            return None;
        }
        varying_input(name, ty)
    };

    let fragment_expr = fs
        .assignments
        .get("gl_FragColor")
        .filter(|_| fs.assignments.len() == 1)
        .ok_or("unsupported fragment output assignments")?;
    let (texture, color_term) = match fragment_expr.as_slice() {
        ["texture2D", "(", s, ",", u, ")"] => (Some((*s, *u)), None),
        ["texture2D", "(", s, ",", u, ")", "*", c] | [c, "*", "texture2D", "(", s, ",", u, ")"] => {
            (Some((*s, *u)), Some(*c))
        }
        [c] => (None, Some(*c)),
        _ => return Err("unsupported fragment color expression"),
    };
    let texture = if let Some((sampler, coord)) = texture {
        if fs.uniforms.get(sampler).copied() != Some("sampler2D") {
            return Err("texture source is not a sampler2D uniform");
        }
        let uv = if let Some(base) = coord.strip_suffix(".xy") {
            if fs.vary.get(base) != Some(&"vec4") {
                return Err("texture coordinate swizzle has no linked vec4 varying");
            }
            uv4_input(base).ok_or("unsupported vec4 texture coordinate")?
        } else if let Some(VaryingInput::Attribute(uv)) = linked_input(coord, "vec2") {
            uv
        } else {
            return Err("texture coordinate has no linked vec2 attribute");
        };
        Some((uv, sampler))
    } else {
        None
    };
    let color = match color_term {
        None => None,
        Some(c) if fs.uniforms.get(c).copied() == Some("vec4") => Some(VaryingInput::Uniform(c)),
        Some(c) => {
            Some(linked_input(c, "vec4").ok_or("color has no linked vec4 attribute or uniform")?)
        }
    };
    let color_attr = match color {
        Some(VaryingInput::Attribute(name) | VaryingInput::AttributeTint(name, _, _)) => Some(name),
        _ => None,
    };
    let locations = attribute_locations(
        &vs,
        attrs,
        [Some(position), color_attr, texture.map(|v| v.0)],
    )?;
    let location = |name: &str| {
        locations
            .get(name)
            .copied()
            .ok_or("active vertex attribute has no linked location")
    };
    let texture = if let Some((uv, sampler)) = texture {
        Some(MeshTexture {
            uv: location(uv)?,
            sampler: sampler.into(),
        })
    } else {
        None
    };
    let color = match color {
        None => MeshColor::White,
        Some(VaryingInput::Attribute(name)) => MeshColor::Attribute(location(name)?),
        Some(VaryingInput::AttributeTint(name, divisor, tint)) => MeshColor::AttributeTint {
            slot: location(name)?,
            divisor,
            tint: tint.into(),
        },
        Some(VaryingInput::Uniform(name)) => MeshColor::Uniform(name.into()),
    };
    Ok(MeshPlan {
        deform: None,
        position: location(position)?,
        layout,
        color,
        texture,
        matrix,
        matrix_tail,
        locations: locations
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heightfield_extrusion_and_ribbon_plan() {
        let v="attribute vec4 p; attribute vec2 t; uniform mat4 m; uniform float floorY; varying vec2 uv; varying float depth; void main(){ float dy=max((p.y-floorY)*p.z,0.0); gl_Position=m*vec4(p.x,p.y-dy,0.0,1.0); uv.x=t.x; uv.y=t.y-dy/10.0; depth=dy/20.0; }";
        let f="varying vec2 uv; varying float depth; uniform sampler2D tex; void main(){ float light=(0.7+clamp(depth*12.0,0.0,1.0)*0.4)*(1.6-depth*0.7); gl_FragColor=texture2D(tex,uv)*light; }";
        let plan = lower(v, f, &HashMap::new()).unwrap();
        assert!(matches!(
            plan.deform,
            Some(DeformPlan::Extrude { shade: true, .. })
        ));
        let (p, uv, _) = DeformDraw::Extrude {
            bottom: 2.,
            upper: false,
            shade: true,
        }
        .vertex([5., 12., 1., 1.], [0.2, 0.5]);
        assert_eq!(p, [5., 2., 0., 1.]);
        assert_eq!(uv, [0.2, -0.5]);
        let v2="attribute vec4 p; attribute vec2 t; uniform mat4 m; uniform float h; uniform float s; uniform float w; varying vec2 uv; float lerp(float k,float a,float b){return a+k*(b-a);} void main(){float dy=lerp(p.z,0.4*s,-0.7*s); gl_Position=m*vec4(p.x,p.y+dy+h,0.0,1.0); uv.x=t.x*w/s; uv.y=p.z;}";
        let f2 =
            "varying vec2 uv; uniform sampler2D tex; void main(){gl_FragColor=texture2D(tex,uv);}";
        assert!(matches!(
            lower(v2, f2, &HashMap::new()).unwrap().deform,
            Some(DeformPlan::Ribbon { .. })
        ));
        assert!(lower(
            &v.replace("depth=dy/20.0;", "depth=dy/20.0; gl_PointSize=3.0;"),
            f,
            &HashMap::new()
        )
        .is_err());
    }
    fn locations() -> HashMap<u32, String> {
        [(5, "p"), (2, "c"), (7, "uv")]
            .into_iter()
            .map(|(slot, name)| (slot, name.into()))
            .collect()
    }

    #[test]
    fn lower_accepts_matrix_chain_tinted_attribute_and_vec4_uv() {
        let vs="attribute vec4 p; attribute vec2 t; attribute vec4 c; uniform mat4 projection; uniform mat4 view; uniform mat4 world; uniform vec4 tint; varying vec4 uv; varying vec4 colour; void main(){ uv=vec4(t.x,t.y,0.0,0.0); colour=(c/255.0)*(tint); gl_Position=(projection*view*world)*p; }";
        let fs="varying vec4 uv; varying vec4 colour; uniform sampler2D tex; void main(){gl_FragColor=texture2D(tex,uv.xy)*colour;\n#if defined(OPTIONAL_OVERDRAW)\ngl_FragColor=vec4(0.0,0.0,0.0,1.0);\n#endif\n}";
        let mesh = lower(vs, fs, &HashMap::new()).unwrap();
        assert_eq!(mesh.matrix.as_deref(), Some("projection"));
        assert_eq!(mesh.matrix_tail, ["view", "world"]);
        assert_eq!(mesh.locations["c"], 2);
        assert!(matches!(
            mesh.color,
            MeshColor::AttributeTint {
                slot: 2,
                divisor: 255.,
                ..
            }
        ));
        assert_eq!(mesh.texture.unwrap().uv, 1);
    }
    #[test]
    fn lower_accepts_affine_solid_uniform_color() {
        lower(
            "attribute vec2 p; void main(){gl_Position=vec4(p,0.0,1.0);}",
            "precision mediump float; uniform vec4 tint; void main(){gl_FragColor=tint;}",
            &locations(),
        )
        .expect("direct position and a solid color uniform");
    }

    #[test]
    fn lower_accepts_affine_vertex_color() {
        lower(
            "attribute vec4 p; attribute vec4 c; uniform mat4 world; varying lowp vec4 shade; void main(){gl_Position=world*p; shade=c;}",
            "precision mediump float; varying lowp vec4 shade; void main(){gl_FragColor=shade;}",
            &locations(),
        ).expect("matrix position and interpolated vertex color");
    }

    #[test]
    fn lower_accepts_unmodulated_texture_with_unused_color_varying() {
        lower(
            "attribute vec4 p; attribute vec4 c; attribute vec2 uv; varying vec2 coord; varying vec4 shade; void main(){gl_Position=p; shade=c; coord=uv;}",
            "precision mediump float; uniform sampler2D page; varying vec2 coord; void main(){gl_FragColor=texture2D(page,coord);}",
            &locations(),
        ).expect("texture sample alone, with an unused vertex varying");
    }

    #[test]
    fn lower_accepts_point_metadata_and_vertex_uniform_color_with_inactive_binding() {
        let bindings = HashMap::from([(0, "inactive_name".into())]);
        let mesh = lower(
            "attribute vec4 unused; attribute vec4 position; uniform mat4 camera; uniform float dotSize; uniform vec4 dye; varying lowp vec4 shade; void main(){gl_Position=camera*position; gl_PointSize=dotSize; shade=dye;}",
            "precision mediump float; varying lowp vec4 shade; void main(){gl_FragColor=shade;}",
            &bindings,
        ).expect("point size does not affect a triangle, and the varying is uniform");
        assert_eq!(mesh.position, 0);
        assert_eq!(mesh.matrix.as_deref(), Some("camera"));
        assert!(matches!(mesh.color, MeshColor::Uniform(name) if name == "dye"));
        assert!(mesh.texture.is_none());
    }
}
