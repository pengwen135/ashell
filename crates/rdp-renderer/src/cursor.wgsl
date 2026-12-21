struct Cursor {
    origin: vec2f,
    size: vec2f,
    desktop: vec2f,
}

@group(0) @binding(0) var sprite: texture_2d<f32>;
@group(0) @binding(1) var<uniform> cursor: Cursor;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) texel: vec2f,
}

// Clip on the GPU, retaining the original top-left for partially visible shapes.
@vertex
fn vertex(@builtin(vertex_index) i: u32) -> Vertex {
    let texel = vec2f(f32(i & 1u), f32(i >> 1u)) * cursor.size;
    let uv = (cursor.origin + texel) / cursor.desktop;
    return Vertex(vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0), texel);
}

@fragment
fn fragment(v: Vertex) -> @location(0) vec4f {
    let xy = clamp(floor(v.texel), vec2f(0.0), cursor.size - vec2f(1.0));
    return textureLoad(sprite, vec2i(xy), 0);
}
