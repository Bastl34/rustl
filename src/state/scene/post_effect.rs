// effects on what a camera rendered (Camera::post_effects, in order) - set from app code, not saved

use crate::rendering::custom_shader::{parse_params, MAX_CUSTOM_PARAMS};

#[derive(Clone)]
pub enum PostEffect
{
    // dual kawase blur, 0..1 (0: off) - the same look at every resolution
    Blur { strength: f32 },
    Shader(PostShader),
}

impl PostEffect
{
    pub fn blur(strength: f32) -> Self
    {
        PostEffect::Blur { strength }
    }

    pub fn shader(path: &str, source: &str) -> Self
    {
        PostEffect::Shader(PostShader::new(path, source))
    }

    pub fn is_active(&self) -> bool
    {
        match self
        {
            PostEffect::Blur { strength } => *strength > 0.0,
            PostEffect::Shader(shader) => shader.strength > 0.0,
        }
    }
}

// wgsl with "fn post(uv: vec2<f32>, color: vec4<f32>) -> vec4<f32>" (resources/shader/post_shader.wgsl has the helpers)
#[derive(Clone)]
pub struct PostShader
{
    pub path: String, // only for warnings
    pub source: String,
    pub strength: f32, // mix of the input (0: off) and the result (1)
    pub params: [f32; MAX_CUSTOM_PARAMS], // values of the "// @param" lines
}

impl PostShader
{
    pub fn new(path: &str, source: &str) -> Self
    {
        let mut params = [0.0; MAX_CUSTOM_PARAMS];
        for param in parse_params(source)
        {
            params[param.slot..param.slot + param.param_type.size()].copy_from_slice(&param.default);
        }

        Self { path: path.to_string(), source: source.to_string(), strength: 1.0, params }
    }

    // by the name of its "// @param" line
    pub fn set_param(&mut self, name: &str, values: &[f32]) -> bool
    {
        let Some(param) = parse_params(&self.source).into_iter().find(|param| param.name == name) else { return false; };

        let count = values.len().min(param.param_type.size());
        self.params[param.slot..param.slot + count].copy_from_slice(&values[..count]);

        true
    }
}
