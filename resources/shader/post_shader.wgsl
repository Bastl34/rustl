// a post effect shader (PostEffect::Shader) - its wgsl is put in at the end, it has "fn post(uv: vec2<f32>, color: vec4<f32>) -> vec4<f32>"

@group(0) @binding(0)
var source : texture_2d<f32>;

@group(0) @binding(1)
var source_sampler : sampler;

struct PostUniform
{
    resolution: vec2<f32>,
    time: f32,
    strength: f32,
    custom_params: array<vec4<f32>, 8>, // values of the "// @param" lines
};

@group(1) @binding(0)
var<uniform> post_uniform : PostUniform;

const PI: f32 = 3.14159265358979323846264338327950288;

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

// the picture of the camera (or of the effect before), linear colors - uv 0..1 from the top left, clamped at the edges
fn get_color(uv: vec2<f32>) -> vec4<f32>
{
    return textureSampleLevel(source, source_sampler, uv, 0.0);
}

// size of the camera picture in pixels
fn get_resolution() -> vec2<f32>
{
    return post_uniform.resolution;
}

// one pixel in uv
fn get_texel() -> vec2<f32>
{
    return 1.0 / post_uniform.resolution;
}

// seconds since the scene started rendering
fn get_time() -> f32
{
    return post_uniform.time;
}

fn custom_param(index: u32) -> f32
{
    return post_uniform.custom_params[index / 4u][index % 4u];
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32>
{
    let color = get_color(in.uv);
    return mix(color, post(in.uv, color), post_uniform.strength);
}
