struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vertex(@builtin(vertex_index) i: u32) -> Vertex {
    let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Vertex(vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0), uv);
}

@group(0) @binding(0) var desktop: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;

@fragment
fn fragment(v: Vertex) -> @location(0) vec4f {
    return vec4f(textureSample(desktop, linear_sampler, v.uv).rgb, 1.0);
}
