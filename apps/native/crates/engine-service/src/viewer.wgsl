// Presentation pass: viewer.metal's vs/fs in WGSL for the Windows/DX12
// backend. Same math, same Params layout (crate::OverlayParams, repr(C)).
// Engine samples are premultiplied extended sRGB. The Windows SDR viewer
// takes premultiplied sRGB, while a capture keeps extended linear P3.

struct Line {
    ends: vec4f,
    color: vec4f,
}
struct Params {
    count: u32,
    reduced: u32,
    whole: u32,
    channels: u32,
    output: vec4f,
    canvas: vec4f,
    drawable: vec2f,
    range: vec2f,
    lines: array<Line, 120>,
}

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> u: Params;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let q = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(q * 2.0 - 1.0, 0.0, 1.0);
}

fn dec(v: f32) -> f32 {
    let m = abs(v);
    return sign(v) * select(pow((m + 0.055) / 1.055, 2.4), m / 12.92, m <= 0.04045);
}
fn pq(n: f32) -> f32 {
    let y = pow(max(n, 0.0) / 10000.0, 2610.0 / 16384.0);
    return pow((3424.0 / 4096.0 + 2413.0 / 128.0 * y) / (1.0 + 2392.0 / 128.0 * y), 2523.0 / 32.0);
}
fn unpq(e: f32) -> f32 {
    let p = pow(max(e, 0.0), 32.0 / 2523.0);
    return 10000.0 * pow(max(p - 3424.0 / 4096.0, 0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p), 16384.0 / 2610.0);
}
// BT.2390 as the engine's output tone (pm_color::tonemap pm_eetf), in nits.
fn eetf(n: f32, source: f32, dst: f32) -> f32 {
    let pw = pq(source);
    let m = pq(dst) / pw;
    let e = clamp(pq(n) / pw, 0.0, 1.0);
    let k = 1.5 * m - 0.5;
    if m >= 1.0 || e < k {
        return unpq(e * pw);
    }
    let t = (e - k) / (1.0 - k);
    let t2 = t * t;
    let t3 = t2 * t;
    return unpq(((2.0 * t3 - 3.0 * t2 + 1.0) * k + (t3 - 2.0 * t2 + t) * (1.0 - k) + (-2.0 * t3 + 3.0 * t2) * m) * pw);
}
fn hlg(l: f32) -> f32 {
    if l <= 1.0 / 12.0 {
        return sqrt(3.0 * max(l, 0.0));
    }
    return 0.17883277 * log(12.0 * l - 0.28466892) + 0.55991073;
}
// Guide colours blend in linear Display P3. Convert the result back to
// sRGB before GPUI samples it, just as for an unobstructed SDR pixel.
fn overlay_srgb(p: vec3f) -> vec3f {
    let c = clamp(vec3f(1.2249402 * p.r - 0.2249402 * p.g,
                        -0.042056955 * p.r + 1.042057 * p.g,
                        -0.019637555 * p.r - 0.07863605 * p.g + 1.0982736 * p.b),
                  vec3f(0.0), vec3f(1.0));
    return select(1.055 * pow(c, vec3f(1.0 / 2.4)) - 0.055, 12.92 * c, c <= vec3f(0.0031308));
}
fn mastering(p: vec3f, o: vec4f) -> vec3f {
    if o.x == 3.0 {
        return overlay_srgb(p);
    }
    if o.x == 0.0 {
        return p;
    }
    var c = vec3f(0.753833 * p.r + 0.198597 * p.g + 0.047570 * p.b,
                  0.045744 * p.r + 0.941777 * p.g + 0.012479 * p.b,
                  -0.001210 * p.r + 0.017602 * p.g + 0.983609 * p.b) * o.w;
    c = vec3f(eetf(c.r, o.y, o.z), eetf(c.g, o.y, o.z), eetf(c.b, o.y, o.z));
    if o.x == 1.0 {
        return vec3f(pq(c.r), pq(c.g), pq(c.b));
    }
    c = max(c / o.z, vec3f(0.0));
    let y = dot(c, vec3f(0.2627, 0.6780, 0.0593));
    let gamma = 1.2 + 0.42 * log(o.z / 1000.0) / log(10.0);
    c = c * select(0.0, pow(y, 1.0 / gamma - 1.0), y > 0.0);
    return vec3f(hlg(c.r), hlg(c.g), hlg(c.b));
}
// The SDR delivery rule (pm_color::delivery, SDR_MIN/SDR_MAX are baked in
// when the pipeline is built) on one premultiplied engine sample (mode 3).
fn deliver(c: vec4f, o: vec4f) -> vec4f {
    if o.x != 3.0 || c.a <= 0.0 {
        return c;
    }
    return vec4f(clamp(c.rgb / c.a, vec3f(SDR_MIN), vec3f(SDR_MAX)) * c.a, c.a);
}
fn texel(i: vec2i, size: vec2i, o: vec4f) -> vec4f {
    return deliver(textureLoad(src, clamp(i, vec2i(0), size - vec2i(1)), 0), o);
}
// A bilinear tap at `uv` (clamped to the edge) of delivered texels.
fn tap(uv: vec2f, o: vec4f) -> vec4f {
    let size = vec2i(textureDimensions(src));
    let q = uv * vec2f(size) - 0.5;
    let i = vec2i(floor(q));
    let f = q - floor(q);
    return mix(mix(texel(i, size, o), texel(i + vec2i(1, 0), size, o), f.x),
               mix(texel(i + vec2i(0, 1), size, o), texel(i + vec2i(1, 1), size, o), f.x), f.y);
}
// A reduced-resolution frame scales to the drawable once, here; a full one
// is read pixel for pixel, so paused frames equal the export. A source
// larger than `extent` is averaged over each drawable pixel's footprint
// (up to 6x6 bilinear taps, premultiplied); a smaller one is sampled once.
fn scaled(p: vec2f, extent: vec2f, o: vec4f) -> vec4f {
    let ratio = vec2f(textureDimensions(src)) / extent;
    let k = vec2i(clamp(ceil(ratio), vec2f(1.0), vec2f(6.0)));
    if k.x == 1 && k.y == 1 {
        return tap(p / extent, o);
    }
    let corner = p - 0.5;
    var sum = vec4f(0.0);
    for (var j = 0; j < k.y; j = j + 1) {
        for (var i = 0; i < k.x; i = i + 1) {
            let q = corner + (vec2f(f32(i), f32(j)) + 0.5) / vec2f(k);
            sum = sum + tap(q / extent, o);
        }
    }
    return sum / f32(k.x * k.y);
}

@fragment
fn fs(@builtin(position) p: vec4f) -> @location(0) vec4f {
    // A source that is the whole composition (a rendered frame from disk, a
    // paused frame drawn at the composition's size) covers the canvas: the
    // drawable shows its window of it, through the same footprint filter as
    // any other reduced source, so the picture is the same whichever it is.
    var c: vec4f;
    if u.whole != 0u {
        c = scaled(u.canvas.xy + p.xy, u.canvas.zw, u.output);
    } else if u.reduced != 0u {
        c = scaled(p.xy, u.drawable, u.output);
    } else {
        c = deliver(textureLoad(src, vec2i(p.xy), 0), u.output);
    }
    var v = select(vec3f(0.0), c.rgb / c.a, c.a > 0.0);
    // The channel view (display only): one channel, or alpha, as grey in the
    // source's own encoding, opaque; or the picture with what is transparent
    // tinted, over black.
    if u.channels >= 1u && u.channels <= 3u {
        v = vec3f(v[u.channels - 1u]);
        c.a = 1.0;
    } else if u.channels == 4u {
        v = vec3f(c.a);
        c.a = 1.0;
    } else if u.channels == 5u {
        v = mix(v * c.a, vec3f(1.0, 0.0, 0.0), 0.5 * (1.0 - c.a));
        c.a = 1.0;
    } else if u.channels == 6u {
        // The frame before the SDR clip, at this pixel's nearest texel.
        let size = vec2f(textureDimensions(src));
        var q: vec2f;
        if u.whole != 0u {
            q = (u.canvas.xy + p.xy) / u.canvas.zw * size;
        } else if u.reduced != 0u {
            q = p.xy / u.drawable * size;
        } else {
            q = p.xy;
        }
        let r = textureLoad(src, vec2i(clamp(q, vec2f(0.0), size - 1.0)), 0);
        let e = select(vec3f(0.0), r.rgb / r.a, r.a > 0.0);
        var l = vec3f(dec(e.r), dec(e.g), dec(e.b));
        if u.range.y > 0.5 {
            l = vec3f(0.6274039 * l.r + 0.3292830 * l.g + 0.0433131 * l.b,
                      0.0690973 * l.r + 0.9195404 * l.g + 0.0113623 * l.b,
                      0.0163914 * l.r + 0.0880133 * l.g + 0.8955953 * l.b);
        }
        let over = max(l.r, max(l.g, l.b)) > u.range.x * 1.0005;
        let outside = min(l.r, min(l.g, l.b)) < -0.0005;
        if over {
            v = mix(v, vec3f(1.0, 0.0, 1.0), 0.6);
        }
        if outside {
            v = mix(v, vec3f(0.0, 1.0, 0.0), 0.6);
        }
    }
    // The SDR sample is already display encoded. Only pixels under a guide
    // need the round trip through linear P3 for blending.
    let sdr = vec4f(v * c.a, c.a);
    if u.output.x == 3.0 && u.count == 0u {
        return sdr;
    }
    v = vec3f(dec(v.r), dec(v.g), dec(v.b));
    v = vec3f(0.8224621 * v.r + 0.1775380 * v.g,
              0.0331941 * v.r + 0.9668058 * v.g,
              0.0170827 * v.r + 0.0723974 * v.g + 0.9105199 * v.b);
    // Overlays are normalized to the whole canvas, cropped or not.
    for (var i = 0u; i < u.count; i = i + 1u) {
        let a = u.lines[i].ends.xy * u.canvas.zw - u.canvas.xy;
        let b = u.lines[i].ends.zw * u.canvas.zw - u.canvas.xy;
        let ab = b - a;
        let t = clamp(dot(p.xy - a, ab) / max(dot(ab, ab), 0.0001), 0.0, 1.0);
        if length(p.xy - (a + t * ab)) <= 1.0 {
            let o = u.lines[i].color;
            let alpha = o.a + c.a * (1.0 - o.a);
            let mixed = o.rgb * o.a + v * c.a * (1.0 - o.a);
            return vec4f(mastering(select(vec3f(0.0), mixed / alpha, alpha > 0.0), u.output) * alpha, alpha);
        }
    }
    if u.output.x == 3.0 {
        return sdr;
    }
    return vec4f(mastering(v, u.output) * c.a, c.a);
}
