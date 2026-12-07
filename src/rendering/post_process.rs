// post effects of the cameras (Camera::post_effects): after a camera rendered, its viewport goes through them and back

use std::{borrow::Cow, collections::{hash_map::DefaultHasher, HashMap}, hash::{Hash, Hasher}};

use wgpu::{BindGroup, BindGroupLayout, Buffer, CommandEncoder, Device, PipelineLayout, RenderPass, RenderPipeline, Sampler, ShaderModule, TextureFormat, TextureView};

use crate::{console_warning, rendering::{custom_shader, wgpu::WGpu}, state::scene::{camera::Camera, post_effect::{PostEffect, PostShader}}};

const MAX_BLUR_STEPS: u32 = 8;

// the blur radius is given in px at this height, other resolutions scale it (the same look everywhere)
const BLUR_REFERENCE_HEIGHT: f32 = 1080.0;
// strength 1: 2^5 - 1 = 31 px radius
const BLUR_EXPONENT: f32 = 5.0;

// resolution, time, strength + the params
const UNIFORM_FLOATS: usize = 4 + custom_shader::MAX_CUSTOM_PARAMS;

const SHADER_TEMPLATE: &str = include_str!("../../resources/shader/post_shader.wgsl");

pub struct PostProcess
{
    base: Option<Base>, // made on the first use
    shaders: HashMap<u64, Option<RenderPipeline>>, // by source - None: invalid (warned once)
    cameras: HashMap<u32, CameraTargets>, // by camera id, dropped in the frame its effects are gone
}

// the texture the scenes render into while a camera has post effects (the surface can not be read)
pub struct PostTarget
{
    base: Option<Base>,
    target: Option<Target>,
}

struct CameraTargets
{
    ping: [Target; 2], // camera viewport sized, each effect reads one and writes the other
    blur: Vec<Target>, // half, quarter, ... - made on the first blur
    uniforms: Vec<(Buffer, BindGroup)>, // per effect index
    used: bool,
}

struct Target
{
    texture: wgpu::Texture,
    view: TextureView,
    bind_group: BindGroup,
    width: u32,
    height: u32,
}

struct Base
{
    format: TextureFormat,
    layout: BindGroupLayout,
    uniform_layout: BindGroupLayout,
    sampler: Sampler,
    module: ShaderModule,
    pipeline_layout: PipelineLayout,
    shader_layout: PipelineLayout, // effect shaders: texture + uniform
    copy: Vec<(u32, RenderPipeline)>, // by sample count
    down: RenderPipeline,
    up: RenderPipeline, // blended over the destination by the blend constant
}

impl PostProcess
{
    pub fn new() -> Self
    {
        Self { base: None, shaders: HashMap::new(), cameras: HashMap::new() }
    }

    // view: what the camera rendered into (needs COPY_SRC - PostTarget), msaa_view: gets the result too, later passes resolve it again
    pub fn render(&mut self, wgpu: &WGpu, encoder: &mut CommandEncoder, view: &TextureView, msaa_view: &Option<TextureView>, cam: &Camera, time: f32)
    {
        let effects = &cam.post_effects;
        let texture = view.texture();

        if !effects.iter().any(PostEffect::is_active) || !texture.usage().contains(wgpu::TextureUsages::COPY_SRC)
        {
            return;
        }

        // whole pixels from the top left, like the camera passes
        let [x, y, w, h] = cam.get_data().viewport_px();
        let x0 = (x.max(0.0) as u32).min(texture.width());
        let y0 = (y.max(0.0) as u32).min(texture.height());
        let width = ((x + w).max(0.0) as u32).min(texture.width()).saturating_sub(x0);
        let height = ((y + h).max(0.0) as u32).min(texture.height()).saturating_sub(y0);

        if width == 0 || height == 0
        {
            return;
        }

        let device = wgpu.device();
        let format = wgpu.surface_config().format;
        let samples = msaa_view.as_ref().map_or(1, |msaa| msaa.texture().sample_count());

        if self.base.as_ref().is_none_or(|base| base.format != format)
        {
            self.base = Some(Base::new(device, format));
            self.shaders.clear();
            self.cameras.clear();
        }

        let Self { base, shaders, cameras } = self;
        let base = base.as_mut().unwrap();
        base.prepare_copy(device, samples);

        for effect in effects
        {
            if let PostEffect::Shader(shader) = effect && shader.strength > 0.0
            {
                shaders.entry(shader_key(shader)).or_insert_with(|| compile(device, base, shader));
            }
        }

        if !cameras.get(&cam.id).is_some_and(|targets| (targets.ping[0].width, targets.ping[0].height) == (width, height))
        {
            cameras.insert(cam.id, CameraTargets::new(device, base, width, height));
        }

        let targets = cameras.get_mut(&cam.id).unwrap();

        targets.used = true;

        if targets.blur.is_empty() && effects.iter().any(|effect| matches!(effect, PostEffect::Blur { strength } if *strength > 0.0))
        {
            targets.blur = create_blur_chain(device, base, width, height);
        }

        while targets.uniforms.len() < effects.len()
        {
            targets.uniforms.push(create_uniform(device, base));
        }

        encoder.copy_texture_to_texture
        (
            wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d { x: x0, y: y0, z: 0 }, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyTextureInfo { texture: &targets.ping[0].texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );

        let mut current = 0;
        for (index, effect) in effects.iter().enumerate()
        {
            let (source, dest) = (&targets.ping[current], &targets.ping[1 - current]);

            match effect
            {
                PostEffect::Blur { strength } if *strength > 0.0 => blur(encoder, base, source, &targets.blur, dest, *strength),
                PostEffect::Shader(shader) if shader.strength > 0.0 =>
                {
                    // invalid: left out
                    let Some(Some(pipeline)) = shaders.get(&shader_key(shader)) else { continue; };
                    let (buffer, uniform) = &targets.uniforms[index];

                    let mut values = [0.0f32; UNIFORM_FLOATS];
                    values[..4].copy_from_slice(&[width as f32, height as f32, time, shader.strength.min(1.0)]);
                    values[4..].copy_from_slice(&shader.params);
                    wgpu.queue_mut().write_buffer(buffer, 0, bytemuck::cast_slice(&values));

                    let mut pass = begin_pass(encoder, &dest.view, None, wgpu::LoadOp::Clear(wgpu::Color::BLACK));
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, &source.bind_group, &[]);
                    pass.set_bind_group(1, uniform, &[]);
                    pass.draw(0..3, 0..1);
                }
                _ => continue,
            }

            current = 1 - current;
        }

        // back into the camera viewport - the msaa texture too, the next passes resolve it over the view again
        let (attachment, resolve_target) = match msaa_view
        {
            Some(msaa_view) => (msaa_view, Some(view)),
            None => (view, None),
        };

        let mut pass = begin_pass(encoder, attachment, resolve_target, wgpu::LoadOp::Load);
        pass.set_viewport(x0 as f32, y0 as f32, width as f32, height as f32, 0.0, 1.0);
        draw(&mut pass, base.copy(samples), &targets.ping[current]);
    }

    // after all cameras of a frame: the targets of cameras without effects go
    pub fn end_frame(&mut self)
    {
        self.cameras.retain(|_, targets| std::mem::take(&mut targets.used));
    }
}

impl PostTarget
{
    pub fn new() -> Self
    {
        Self { base: None, target: None }
    }

    // the view the scenes have to render into - None: no post effects, render into the output (the texture is dropped then)
    pub fn prepare(&mut self, wgpu: &WGpu, needed: bool, width: u32, height: u32) -> Option<TextureView>
    {
        if !needed
        {
            self.target = None;
            return None;
        }

        let device = wgpu.device();
        let format = wgpu.surface_config().format;

        if self.base.as_ref().is_none_or(|base| base.format != format)
        {
            self.base = Some(Base::new(device, format));
            self.target = None;
        }

        let base = self.base.as_ref().unwrap();

        if self.target.as_ref().is_none_or(|target| (target.width, target.height) != (width, height))
        {
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC;
            self.target = Some(Target::new(device, base, width, height, usage));
        }

        self.target.as_ref().map(|target| target.view.clone())
    }

    // the picture of the scenes into the output
    pub fn present(&self, encoder: &mut CommandEncoder, output: &TextureView)
    {
        let (Some(base), Some(target)) = (self.base.as_ref(), self.target.as_ref()) else { return; };

        let mut pass = begin_pass(encoder, output, None, wgpu::LoadOp::Clear(wgpu::Color::BLACK));
        draw(&mut pass, base.copy(1), target);
    }
}

impl CameraTargets
{
    fn new(device: &Device, base: &Base, width: u32, height: u32) -> Self
    {
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        let ping = [Target::new(device, base, width, height, usage), Target::new(device, base, width, height, usage)];

        Self { ping, blur: vec![], uniforms: vec![], used: false }
    }
}

impl Target
{
    fn new(device: &Device, base: &Base, width: u32, height: u32, usage: wgpu::TextureUsages) -> Self
    {
        let texture = device.create_texture(&wgpu::TextureDescriptor
        {
            label: Some("post effect"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: base.format,
            usage,
            view_formats: &[],
        });

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor
        {
            label: Some("post effect"),
            layout: &base.layout,
            entries:
            &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&base.sampler) },
            ],
        });

        Self { texture, view, bind_group, width, height }
    }
}

impl Base
{
    fn new(device: &Device, format: TextureFormat) -> Self
    {
        let module = device.create_shader_module(wgpu::include_wgsl!("../../resources/shader/post_process.wgsl"));

        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor
        {
            label: Some("post effect"),
            entries:
            &[
                wgpu::BindGroupLayoutEntry
                {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture
                    {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry
                {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor
        {
            label: Some("post effect uniform"),
            entries:
            &[
                wgpu::BindGroupLayoutEntry
                {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });

        // clamp to edge (default)
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor
        {
            label: Some("post effect"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor
        {
            label: Some("post effect"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });

        let shader_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor
        {
            label: Some("post effect shader"),
            bind_group_layouts: &[Some(&layout), Some(&uniform_layout)],
            ..Default::default()
        });

        let constant = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::OneMinusConstant, operation: wgpu::BlendOperation::Add };

        let copy = vec![(1, create_pipeline(device, &pipeline_layout, &module, "fs_copy", format, None, 1))];
        let down = create_pipeline(device, &pipeline_layout, &module, "fs_down", format, None, 1);
        let up = create_pipeline(device, &pipeline_layout, &module, "fs_up", format, Some(wgpu::BlendState { color: constant, alpha: constant }), 1);

        Self { format, layout, uniform_layout, sampler, module, pipeline_layout, shader_layout, copy, down, up }
    }

    fn prepare_copy(&mut self, device: &Device, samples: u32)
    {
        if !self.copy.iter().any(|(count, _)| *count == samples)
        {
            let pipeline = create_pipeline(device, &self.pipeline_layout, &self.module, "fs_copy", self.format, None, samples);
            self.copy.push((samples, pipeline));
        }
    }

    // prepare_copy made it
    fn copy(&self, samples: u32) -> &RenderPipeline
    {
        &self.copy.iter().find(|(count, _)| *count == samples).unwrap().1
    }
}

fn create_pipeline(device: &Device, layout: &PipelineLayout, module: &ShaderModule, entry_point: &str, format: TextureFormat, blend: Option<wgpu::BlendState>, samples: u32) -> RenderPipeline
{
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor
    {
        label: Some(entry_point),
        layout: Some(layout),
        vertex: wgpu::VertexState
        {
            module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState
        {
            module,
            entry_point: Some(entry_point),
            targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
        multiview_mask: None,
        cache: None,
    })
}

fn create_blur_chain(device: &Device, base: &Base, width: u32, height: u32) -> Vec<Target>
{
    let mut chain = vec![];

    for level in 1..=MAX_BLUR_STEPS
    {
        let (level_width, level_height) = ((width >> level).max(1), (height >> level).max(1));
        chain.push(Target::new(device, base, level_width, level_height, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING));

        if level_width.min(level_height) <= 1
        {
            break;
        }
    }

    chain
}

fn create_uniform(device: &Device, base: &Base) -> (Buffer, BindGroup)
{
    let buffer = device.create_buffer(&wgpu::BufferDescriptor
    {
        label: Some("post effect uniform"),
        size: (UNIFORM_FLOATS * size_of::<f32>()) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor
    {
        label: Some("post effect uniform"),
        layout: &base.uniform_layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
    });

    (buffer, bind_group)
}

fn shader_key(shader: &PostShader) -> u64
{
    let mut hasher = DefaultHasher::new();
    shader.source.hash(&mut hasher);
    hasher.finish()
}

// post_shader.wgsl + accessors of the params + the effect - None on an error
fn compile(device: &Device, base: &Base, shader: &PostShader) -> Option<RenderPipeline>
{
    let accessors: Vec<String> = custom_shader::parse_params(&shader.source).iter().map(custom_shader::param_accessor).collect();
    let source = format!("{}\n// ****************************** post effect ******************************\n\n{}\n{}", SHADER_TEMPLATE, accessors.join("\n"), shader.source);

    if let Err(error) = custom_shader::check_params(&shader.source).and_then(|_| custom_shader::validate(&source))
    {
        console_warning!("post effect '{}': {}", shader.path, error);
        return None;
    }

    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("post effect"), source: wgpu::ShaderSource::Wgsl(Cow::Owned(source)) });

    Some(create_pipeline(device, &base.shader_layout, &module, "fs_main", base.format, None, 1))
}

// dual kawase: down into the chain, back up, the deepest step faded in by the strength
fn blur(encoder: &mut CommandEncoder, base: &Base, source: &Target, chain: &[Target], dest: &Target, strength: f32)
{
    // 2^(exponent * strength) - 1 px at the reference height
    let radius = (2.0_f32.powf(BLUR_EXPONENT * strength.clamp(0.0, 1.0)) - 1.0) * source.height as f32 / BLUR_REFERENCE_HEIGHT;

    let steps = (radius + 1.0).log2().min(chain.len() as f32);
    let count = (steps.ceil() as usize).max(1);
    let fraction = (steps - (count - 1) as f32).clamp(0.0, 1.0);
    let amount = |level: usize| if level + 1 == count { fraction } else { 1.0 };

    for level in 1..=count
    {
        let from = if level == 1 { source } else { &chain[level - 2] };
        let mut pass = begin_pass(encoder, &chain[level - 1].view, None, wgpu::LoadOp::Clear(wgpu::Color::BLACK));
        draw(&mut pass, &base.down, from);
    }

    for level in (1..count).rev()
    {
        let mut pass = begin_pass(encoder, &chain[level - 1].view, None, wgpu::LoadOp::Load);
        set_amount(&mut pass, amount(level));
        draw(&mut pass, &base.up, &chain[level]);
    }

    // the sharp picture, the blurred one over it
    let mut pass = begin_pass(encoder, &dest.view, None, wgpu::LoadOp::Clear(wgpu::Color::BLACK));
    draw(&mut pass, base.copy(1), source);
    set_amount(&mut pass, amount(0));
    draw(&mut pass, &base.up, &chain[0]);
}

fn begin_pass<'a>(encoder: &'a mut CommandEncoder, view: &TextureView, resolve_target: Option<&TextureView>, load: wgpu::LoadOp<wgpu::Color>) -> RenderPass<'a>
{
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor
    {
        label: Some("post effect"),
        color_attachments:
        &[
            Some(wgpu::RenderPassColorAttachment
            {
                view,
                resolve_target,
                ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                depth_slice: None,
            })
        ],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

// how much of the up step covers the destination
fn set_amount(pass: &mut RenderPass, amount: f32)
{
    let amount = amount as f64;
    pass.set_blend_constant(wgpu::Color { r: amount, g: amount, b: amount, a: amount });
}

fn draw(pass: &mut RenderPass, pipeline: &RenderPipeline, source: &Target)
{
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &source.bind_group, &[]);
    pass.draw(0..3, 0..1);
}
