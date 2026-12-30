struct View {
    clip: mat4x4f,
    // For drawing the sky: direction = forward + x * right + y * up.
    right: vec4f,
    up: vec4f,
    forward: vec4f,
    eye: vec4f,
    sun: vec4f,
    shadow: array<mat4x4f, 2>,
    // width, height, mode (0 game, 1 clay, 2 marked objects only in colour), shadows on
    size: vec4f,
};
struct Surface {
    color: vec4f,
    // roughness, metallic, alpha test (negative: none), flags (1 base, 2 normal, 4 roughness map, 8 opacity map, 16 emissive,
    // 32 detail colour, 64 detail roughness, 128 detail opacity,
    // 256 metallic map, 512 clear coat map, 1024 mirrors the sky)
    factors: vec4f,
    detail_strength: vec4f,
    // Scale of the detail maps in xy, strength and roughness of the clear coat in zw.
    detail_scale: vec4f,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var smooth_: sampler;
@group(0) @binding(2) var compare_: sampler_comparison;
@group(0) @binding(3) var shadow_map: texture_depth_2d_array;

@group(1) @binding(0) var<uniform> surface: Surface;
@group(1) @binding(1) var base_map: texture_2d<f32>;
@group(1) @binding(2) var normal_map: texture_2d<f32>;
@group(1) @binding(3) var rough_map: texture_2d<f32>;
@group(1) @binding(4) var opacity_map: texture_2d<f32>;
@group(1) @binding(5) var detail_map: texture_2d<f32>;
@group(1) @binding(6) var detail_rough_map: texture_2d<f32>;
@group(1) @binding(7) var detail_opacity_map: texture_2d<f32>;
@group(1) @binding(8) var metal_map: texture_2d<f32>;
@group(1) @binding(9) var coat_map: texture_2d<f32>;

struct Corner {
    @location(0) pos: vec3f,
    @location(1) normal: vec2f,
    @location(2) uv: vec2f,
    // Rows of the placement matrix.
    @location(3) m0: vec4f,
    @location(4) m1: vec4f,
    @location(5) m2: vec4f,
    @location(6) tint: vec4f,
};
struct Fragment {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) @interpolate(flat) tint: vec4f,
};

fn unpack(p: vec2f) -> vec3f {
    var n = vec3f(p, 1.0 - abs(p.x) - abs(p.y));
    let t = max(-n.z, 0.0);
    n.x += select(t, -t, n.x >= 0.0);
    n.y += select(t, -t, n.y >= 0.0);
    return normalize(n);
}

fn place(c: Corner) -> vec3f {
    let p = vec4f(c.pos, 1.0);
    return vec3f(dot(c.m0, p), dot(c.m1, p), dot(c.m2, p));
}

@vertex fn mesh_vertex(c: Corner) -> Fragment {
    var out: Fragment;
    out.world = place(c);
    out.clip = view.clip * vec4f(out.world, 1.0);
    let x = vec3f(c.m0.x, c.m1.x, c.m2.x);
    let y = vec3f(c.m0.y, c.m1.y, c.m2.y);
    let z = vec3f(c.m0.z, c.m1.z, c.m2.z);
    let n = unpack(c.normal);
    let turn = select(-1.0, 1.0, dot(cross(x, y), z) >= 0.0);
    out.normal = turn * normalize(n.x * cross(y, z) + n.y * cross(z, x) + n.z * cross(x, y));
    // The model files count texture rows from the bottom.
    out.uv = vec2f(c.uv.x, 1.0 - c.uv.y);
    out.tint = c.tint;
    return out;
}

const HAZE = vec3f(0.50, 0.70, 0.96);
const SUN = vec3f(3.1, 2.75, 2.15);

// Off for surfaces of which the picture has no holes. A card that knows this draws nothing that is hidden.
override HOLES: bool = true;

fn has(flag: u32) -> bool { return (u32(surface.factors.w) & flag) != 0u; }

fn opacity_at(uv: vec2f) -> f32 {
    var alpha = surface.color.a;
    if has(8u) { alpha *= textureSample(opacity_map, smooth_, uv).x; }
    if has(128u) {
        let detail = textureSample(detail_opacity_map, smooth_, uv * surface.detail_scale.xy).x;
        alpha *= saturate(1.0 + (detail * 2.0 - 1.0) * surface.detail_strength.z);
    }
    return alpha;
}

fn shade_shadow(world: vec3f, normal: vec3f) -> f32 {
    if view.size.w == 0.0 { return 1.0; }
    for (var i = 0; i < 2; i++) {
        let p = view.shadow[i] * vec4f(world + normal * (0.03 + 0.12 * f32(i)), 1.0);
        let uv = vec2f(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
        if all(uv > vec2f(0.005)) && all(uv < vec2f(0.995)) && p.z > 0.0 && p.z < 1.0 {
            var sum = 0.0;
            let texel = 1.0 / 2048.0;
            for (var x = -1; x <= 1; x++) {
                for (var y = -1; y <= 1; y++) {
                    sum += textureSampleCompareLevel(shadow_map, compare_, uv + vec2f(f32(x), f32(y)) * texel, i, p.z);
                }
            }
            return sum / 9.0;
        }
    }
    return 1.0;
}

fn sky(dir: vec3f) -> vec3f {
    let h = clamp(dir.z, 0.0, 1.0);
    let base = mix(HAZE, vec3f(0.12, 0.27, 0.74), pow(h, 0.5));
    let glow = pow(max(dot(dir, view.sun.xyz), 0.0), 350.0) * 3.0 + pow(max(dot(dir, view.sun.xyz), 0.0), 8.0) * 0.15;
    return base + vec3f(1.0, 0.92, 0.78) * glow;
}

// ACESFitted of the game (common/postFx/hdr/ACES.h.hlsl); the light below is measured with it from recorded gameplay.
fn finish(color: vec3f, world: vec3f) -> vec3f {
    // eye.w is 0 for a map view, which has no distance to look through.
    let distance = length(world - view.eye.xyz) * view.eye.w;
    let c = mix(HAZE, color, exp(-distance * 0.0002));
    let v = vec3f(dot(vec3f(0.59719, 0.35458, 0.04823), c), dot(vec3f(0.076, 0.90834, 0.01566), c), dot(vec3f(0.0284, 0.13383, 0.83777), c));
    let t = (v * (v + 0.0245786) - 0.000090537) / (v * (0.983729 * v + 0.432951) + 0.238081);
    return saturate(vec3f(dot(vec3f(1.60475, -0.53108, -0.07367), t), dot(vec3f(-0.10208, 1.10813, -0.00605), t), dot(vec3f(-0.00327, -0.07276, 1.07602), t)));
}

@fragment fn mesh_fragment(f: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4f {
    let clay = view.size.z == 1.0;
    // Sampled before any branch that depends on the pixel: derivatives are undefined inside one. Most surfaces have two or three of
    // these, and looking at the others would take as long as at real ones.
    var base = vec3f(1.0); var bump = vec2f(0.5); var detail = vec3f(0.5);
    var rough_texel = 1.0; var detail_rough = 0.5; var metal_texel = 1.0; var coat_texel = 1.0;
    if has(1u) { base = textureSample(base_map, smooth_, f.uv).rgb; }
    if has(2u) { bump = textureSample(normal_map, smooth_, f.uv).xy; }
    if has(4u) { rough_texel = textureSample(rough_map, smooth_, f.uv).x; }
    if has(32u) { detail = textureSample(detail_map, smooth_, f.uv * surface.detail_scale.xy).rgb; }
    if has(64u) { detail_rough = textureSample(detail_rough_map, smooth_, f.uv * surface.detail_scale.xy).x; }
    if has(256u) { metal_texel = textureSample(metal_map, smooth_, f.uv).x; }
    if has(512u) { coat_texel = textureSample(coat_map, smooth_, f.uv).x; }
    let alpha = opacity_at(f.uv);
    let dx = dpdx(f.world); let dy = dpdy(f.world);
    let ux = dpdx(f.uv); let uy = dpdy(f.uv);

    if HOLES && surface.factors.z >= 0.0 && alpha < surface.factors.z { discard; }

    // The same mix as defaultMat.hlsl of the game.
    var texel = vec3f(1.0);
    if has(1u) { texel = base; }
    if has(32u) { texel = saturate(texel + (detail * 2.0 - 1.0) * surface.detail_strength.x); }
    var albedo = surface.color.rgb * texel;
    if clay { albedo = vec3f(0.55); }
    albedo = mix(albedo, f.tint.rgb, f.tint.a);

    var n = normalize(f.normal) * select(-1.0, 1.0, front);
    if has(2u) && !clay {
        let px = cross(dy, n); let py = cross(n, dx);
        let t = px * ux.x + py * uy.x;
        let b = px * ux.y + py * uy.y;
        let size = max(dot(t, t), dot(b, b));
        if size > 0.0 {
            let k = inverseSqrt(size);
            let m = bump * 2.0 - 1.0;
            let mz = sqrt(max(1.0 - dot(m, m), 0.0));
            // Down in the picture is minus y of the relief.
            n = normalize(t * k * m.x - b * k * m.y + n * mz);
        }
    }
    var rough_map_value = 1.0;
    if has(4u) { rough_map_value = rough_texel; }
    if has(64u) { rough_map_value = saturate(rough_map_value + (detail_rough * 2.0 - 1.0) * surface.detail_strength.y); }
    var rough = surface.factors.x * rough_map_value;
    if clay { rough = 1.0; }
    var metal = surface.factors.y;
    if has(256u) { metal *= metal_texel; }
    if clay { metal = 0.0; }

    let eye = normalize(view.eye.xyz - f.world);
    let sun = view.sun.xyz;
    let light = max(dot(n, sun), 0.0);
    var lit = 0.0;
    if light > 0.0 { lit = light * shade_shadow(f.world, normalize(f.normal) * select(-1.0, 1.0, front)); }
    let ambient = mix(vec3f(0.36, 0.36, 0.36), vec3f(0.58, 0.68, 0.84), n.z * 0.5 + 0.5);
    var color = albedo * (1.0 - metal) * (ambient + SUN * lit);
    // Leaves are the pictures with holes: they let light through from behind.
    if surface.factors.z >= 0.0 && !clay { color += albedo * SUN * 0.24; }

    let half_ = normalize(eye + sun);
    let a = max(rough * rough, 0.02);
    let nh = max(dot(n, half_), 0.0);
    let d = nh * nh * (a * a - 1.0) + 1.0;
    let f0 = mix(vec3f(0.04), albedo, metal);
    let fresnel = f0 + (1.0 - f0) * pow(1.0 - max(dot(n, eye), 0.0), 5.0) * (1.0 - rough);
    let highlight = min(a * a / (3.1416 * d * d) * 0.25, 8.0);
    color += fresnel * highlight * lit * 2.0;
    // Reflected ground, for directions below the horizon.
    let up = reflect(-eye, n);
    let around = mix(vec3f(0.22, 0.21, 0.19), sky(up), smoothstep(-0.12, 0.06, up.z));
    if has(1024u) { color += fresnel * around * (1.0 - rough) * (1.0 - rough); }
    else { color += albedo * metal * ambient; }
    var coat = surface.detail_scale.z;
    if has(512u) { coat *= coat_texel; }
    if coat > 0.0 && has(1024u) && !clay {
        let k = coat * (0.04 + 0.96 * pow(1.0 - max(dot(n, eye), 0.0), 5.0)) * (1.0 - surface.detail_scale.w);
        color = color * (1.0 - k) + around * k;
    }
    if has(16u) && !clay { color += albedo * 0.8; }
    return vec4f(finish(color, f.world), select(1.0, alpha, surface.factors.z < 0.0));
}

@vertex fn shadow_vertex(c: Corner) -> Fragment {
    var out: Fragment;
    out.world = place(c);
    out.clip = view.clip * vec4f(out.world, 1.0);
    // The model files count texture rows from the bottom.
    out.uv = vec2f(c.uv.x, 1.0 - c.uv.y);
    return out;
}
@fragment fn shadow_fragment(f: Fragment) {
    let alpha = opacity_at(f.uv);
    if HOLES && surface.factors.z >= 0.0 && alpha < surface.factors.z { discard; }
}

struct SkyOut { @builtin(position) clip: vec4f, @location(0) at: vec2f };
@vertex fn sky_vertex(@builtin(vertex_index) i: u32) -> SkyOut {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    return SkyOut(vec4f(p, 0.0, 1.0), p);
}
@fragment fn sky_fragment(s: SkyOut) -> @location(0) vec4f {
    let dir = normalize(view.forward.xyz + s.at.x * view.right.xyz + s.at.y * view.up.xyz);
    if view.size.z == 1.0 { return vec4f(0.10, 0.11, 0.13, 1.0); }
    return vec4f(finish(sky(dir), view.eye.xyz), 1.0);
}

struct WaterOut { @builtin(position) clip: vec4f, @location(0) world: vec3f, @location(1) color: vec4f };
@vertex fn water_vertex(@location(0) pos: vec3f, @location(1) color: vec4f) -> WaterOut {
    return WaterOut(view.clip * vec4f(pos, 1.0), pos, color);
}
@fragment fn water_fragment(w: WaterOut) -> @location(0) vec4f {
    let p = w.world.xy;
    let ripple = vec2f(
        sin(p.x * 2.1 + p.y * 1.3) + sin(p.x * 4.7 - p.y * 3.9),
        sin(p.y * 2.3 - p.x * 1.1) + sin(p.y * 5.1 + p.x * 4.3),
    ) * 0.012;
    let n = normalize(vec3f(ripple, 1.0));
    let eye = normalize(view.eye.xyz - w.world);
    let mirror = reflect(-eye, n);
    let fresnel = 0.04 + 0.96 * pow(1.0 - max(dot(n, eye), 0.0), 4.0);
    // The game's canal water is a dim olive mirror: it reflects houses and quays more than open sky, and mud shows through.
    let above = sky(vec3f(mirror.xy, abs(mirror.z)));
    let dim = mix(vec3f(dot(above, vec3f(0.2126, 0.7152, 0.0722))), above, 0.2) * vec3f(0.97, 1.0, 0.82);
    let body = w.color.rgb + vec3f(0.020, 0.024, 0.012);
    let color = mix(body, dim, fresnel * 0.5);
    // From above there is no mirrored sky, and black water reads as a hole in the map.
    let shown = color + vec3f(0.018, 0.028, 0.016) * (1.0 - view.eye.w);
    return vec4f(finish(shown, w.world), 0.985);
}

struct LineOut { @builtin(position) clip: vec4f, @location(0) color: vec4f };
@vertex fn line_vertex(
    @builtin(vertex_index) i: u32,
    @location(0) a: vec3f, @location(1) b: vec3f, @location(2) color: vec4f, @location(3) pixels: f32,
) -> LineOut {
    var from_ = view.clip * vec4f(a, 1.0);
    var to = view.clip * vec4f(b, 1.0);
    let near = 0.02;
    if from_.w < near && to.w < near { return LineOut(vec4f(0.0, 0.0, -1.0, 1.0), color); }
    if from_.w < near { from_ = mix(from_, to, (near - from_.w) / (to.w - from_.w)); }
    if to.w < near { to = mix(to, from_, (near - to.w) / (from_.w - to.w)); }
    let s = (to.xy / to.w - from_.xy / from_.w) * view.size.xy;
    let side = normalize(vec2f(-s.y, s.x) + vec2f(1e-6, 0.0)) * pixels / view.size.xy;
    let end = i == 1u || i == 2u || i == 4u;
    let left = i == 0u || i == 1u || i == 3u;
    var p = from_;
    if end { p = to; }
    p = vec4f(p.xy + side * select(-1.0, 1.0, left) * p.w, p.z, p.w);
    return LineOut(p, color);
}
@fragment fn line_fragment(l: LineOut) -> @location(0) vec4f { return l.color; }
@vertex fn flat_vertex(@location(0) pos: vec3f, @location(1) color: vec4f) -> LineOut {
    return LineOut(view.clip * vec4f(pos, 1.0), color);
}
