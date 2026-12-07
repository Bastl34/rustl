// post effects: copies + the dual kawase blur (down over smaller and smaller textures and back up)

@group(0) @binding(0)
var source : texture_2d<f32>;

@group(0) @binding(1)
var source_sampler : sampler;

struct VertexOutput
{
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx : u32) -> VertexOutput
{
    // fullscreen triangle, uv from the top left
    let uv = vec2<f32>(f32((idx << 1u) & 2u), f32(idx & 2u));

    var out: VertexOutput;
    out.pos = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    out.uv = uv;
    return out;
}

fn sample_at(uv: vec2<f32>, x: f32, y: f32) -> vec4<f32>
{
    // offsets in source texels
    let texel = 1.0 / vec2<f32>(textureDimensions(source));
    return textureSample(source, source_sampler, uv + vec2<f32>(x, y) * texel);
}

@fragment
fn fs_copy(in: VertexOutput) -> @location(0) vec4<f32>
{
    return sample_at(in.uv, 0.0, 0.0);
}

@fragment
fn fs_down(in: VertexOutput) -> @location(0) vec4<f32>
{
    var color = sample_at(in.uv, 0.0, 0.0) * 4.0;
    color += sample_at(in.uv, -1.0, -1.0) + sample_at(in.uv, 1.0, -1.0) + sample_at(in.uv, -1.0, 1.0) + sample_at(in.uv, 1.0, 1.0);

    return color / 8.0;
}

@fragment
fn fs_up(in: VertexOutput) -> @location(0) vec4<f32>
{
    var color = sample_at(in.uv, -1.0, 0.0) + sample_at(in.uv, 1.0, 0.0) + sample_at(in.uv, 0.0, -1.0) + sample_at(in.uv, 0.0, 1.0);
    color += (sample_at(in.uv, -0.5, -0.5) + sample_at(in.uv, 0.5, -0.5) + sample_at(in.uv, -0.5, 0.5) + sample_at(in.uv, 0.5, 0.5)) * 2.0;

    return color / 12.0;
}
