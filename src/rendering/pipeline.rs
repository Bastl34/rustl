use std::borrow::Cow;

use wgpu::{ShaderModule, BindGroupLayout};

use crate::{console_log, render_item_impl_default, state::helper::render_item::RenderItem};

use super::{wgpu::WGpu, vertex_buffer::Vertex, texture::{self}, instance::Instance, skeleton::MAX_JOINTS, morph_target::MAX_MORPH_TARGETS, shadow::MAX_SHADOW_VIEWS};

pub struct Pipeline
{
    pub name: String,
    pub fragment_attachment: bool, // TODO: currently not implemented
    pub additive: bool, // color pipelines: adds the color (scaled by alpha) instead of blending over

    shader: ShaderModule,
    pipeline: Option<wgpu::RenderPipeline>,
    constants: Vec<(String, f64)>, // override values (std + shadow pipelines)
    fs_entry: &'static str, // fragment entry point (std + shadow pipelines)
    outline: bool, // the outline hull: vs_outline / fs_outline, front faces culled
}

crate::render_item_send_sync!(Pipeline);

impl RenderItem for Pipeline
{
    render_item_impl_default!();
}

impl Pipeline
{
    // color / depth pipeline from an already compiled module (material shaders share one module for all variants)
    pub fn new_color(wgpu: &mut WGpu, name: &str, shader: &ShaderModule, fs_entry: &'static str, constants: Vec<(String, f64)>, bind_group_layouts: &[&BindGroupLayout], depth_compare: bool, depth_write: bool, additive: bool, reverse_z: bool, samples: u32, polygon_mode: wgpu::PolygonMode) -> Pipeline
    {
        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment: true,
            additive,

            shader: shader.clone(),
            pipeline: None,
            constants,
            fs_entry,
            outline: false,
        };

        pipe.create_std(wgpu, bind_group_layouts, true, depth_compare, depth_write, reverse_z, true, samples, polygon_mode);

        pipe
    }

    // depth pre-pass pipeline from an already compiled module: the vertex stage only
    pub fn new_depth_only(wgpu: &mut WGpu, name: &str, shader: &ShaderModule, constants: Vec<(String, f64)>, bind_group_layouts: &[&BindGroupLayout], depth_compare: bool, depth_write: bool, reverse_z: bool) -> Pipeline
    {
        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment: false,
            additive: false,

            shader: shader.clone(),
            pipeline: None,
            constants,
            fs_entry: "fs_depth",
            outline: false,
        };

        pipe.create_std(wgpu, bind_group_layouts, true, depth_compare, depth_write, reverse_z, false, 1, wgpu::PolygonMode::Fill);

        pipe
    }

    // shadow pipeline of a material shader (vertex hook + alpha test in fs_material)
    pub fn new_shadow_material(wgpu: &mut WGpu, name: &str, shader: &ShaderModule, constants: Vec<(String, f64)>, bind_group_layouts: &[&BindGroupLayout]) -> Pipeline
    {
        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment: false,
            additive: false,

            shader: shader.clone(),
            pipeline: None,
            constants,
            fs_entry: "fs_material",
            outline: false,
        };

        pipe.create_shadow(wgpu, bind_group_layouts, true);

        pipe
    }

    pub fn new_std(wgpu: &mut WGpu, name: &str, shader_source: &String, bind_group_layouts: &[&BindGroupLayout], max_lights: u32, depth_stencil: bool, depth_compare: bool, depth_write: bool, reverse_z: bool, fragment_attachment: bool, samples: u32, polygon_mode: wgpu::PolygonMode) -> Pipeline
    {
        let shader;
        {
            let device = wgpu.device();

            // shader
            let prepared_shader = Self::prepare_shader(shader_source, max_lights);
            shader = device.create_shader_module(wgpu::ShaderModuleDescriptor
            {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(&prepared_shader)).into(),
            });
        }

        // create pipe
        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment,
            additive: false,

            shader,
            pipeline: None,
            constants: vec![],
            fs_entry: "fs_main",
            outline: false,
        };

        pipe.create_std(wgpu, bind_group_layouts, depth_stencil, depth_compare, depth_write, reverse_z, fragment_attachment, samples, polygon_mode);

        pipe
    }

    // the outline hull (material outline): depth tested and written, front faces culled
    pub fn new_outline(wgpu: &mut WGpu, name: &str, shader_source: &String, bind_group_layouts: &[&BindGroupLayout], max_lights: u32, reverse_z: bool, samples: u32) -> Pipeline
    {
        let prepared_shader = Self::prepare_shader(shader_source, max_lights);
        let shader = wgpu.device().create_shader_module(wgpu::ShaderModuleDescriptor
        {
            label: Some(name),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(&prepared_shader)).into(),
        });

        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment: true,
            additive: false,

            shader,
            pipeline: None,
            constants: vec![],
            fs_entry: "fs_outline",
            outline: true,
        };

        pipe.create_std(wgpu, bind_group_layouts, true, true, true, reverse_z, true, samples, wgpu::PolygonMode::Fill);

        pipe
    }

    pub fn new_std_additive(wgpu: &mut WGpu, name: &str, shader_source: &String, bind_group_layouts: &[&BindGroupLayout], max_lights: u32, depth_compare: bool, reverse_z: bool, samples: u32, polygon_mode: wgpu::PolygonMode) -> Pipeline
    {
        let prepared_shader = Self::prepare_shader(shader_source, max_lights);
        let shader = wgpu.device().create_shader_module(wgpu::ShaderModuleDescriptor
        {
            label: Some(name),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(&prepared_shader)).into(),
        });

        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment: true,
            additive: true,

            shader,
            pipeline: None,
            constants: vec![],
            fs_entry: "fs_main",
            outline: false,
        };

        pipe.create_std(wgpu, bind_group_layouts, true, depth_compare, false, reverse_z, true, samples, polygon_mode);

        pipe
    }

    pub fn new_shadow(wgpu: &mut WGpu, name: &str, shader_source: &String, bind_group_layouts: &[&BindGroupLayout], alpha_test: bool) -> Pipeline
    {
        let shader;
        {
            let device = wgpu.device();

            // shader (no lights needed - only joints/morph target amounts are replaced)
            let prepared_shader = Self::prepare_shader(shader_source, 0);
            shader = device.create_shader_module(wgpu::ShaderModuleDescriptor
            {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(&prepared_shader)).into(),
            });
        }

        // create pipe
        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment: false,
            additive: false,

            shader,
            pipeline: None,
            constants: vec![],
            fs_entry: "fs_main",
            outline: false,
        };

        pipe.create_shadow(wgpu, bind_group_layouts, alpha_test);

        pipe
    }

    pub fn create_shadow(&mut self, wgpu: &mut WGpu, bind_group_layouts: &[&BindGroupLayout], alpha_test: bool)
    {
        // depth-only pass rendering into one shadow atlas layer
        // alpha_test: adds a fragment stage without color targets which discards cutout pixels
        // (alpha textured casters like leaves) - opaque casters stay vertex-only

        let device = wgpu.device();

        let layout_name = format!("{} Layout", self.name);
        let bind_group_layouts: Vec<Option<&BindGroupLayout>> = bind_group_layouts.iter().map(|l| Some(*l)).collect();
        let render_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor
        {
            label: Some(layout_name.as_str()),
            bind_group_layouts: &bind_group_layouts,
            ..Default::default()
        });

        let constants: Vec<(&str, f64)> = self.constants.iter().map(|(name, value)| (name.as_str(), *value)).collect();

        let mut fragment_state = None;
        if alpha_test
        {
            fragment_state = Some(wgpu::FragmentState
            {
                module: &self.shader,
                entry_point: Some(self.fs_entry),
                targets: &[],
                compilation_options: wgpu::PipelineCompilationOptions { constants: &constants, ..Default::default() },
            });
        }

        let render_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor
        {
            label: Some(&self.name),
            layout: Some(&render_pipeline_layout),
            vertex: wgpu::VertexState
            {
                module: &self.shader,
                entry_point: Some(if self.outline { "vs_outline" } else { "vs_main" }),
                buffers:
                &[
                    Some(Vertex::desc()),
                    Some(Instance::desc())
                ],
                compilation_options: wgpu::PipelineCompilationOptions { constants: &constants, ..Default::default() },
            },
            fragment: fragment_state,
            primitive: wgpu::PrimitiveState
            {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState
            {
                format: texture::Texture::DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),

                // constant + slope-scaled bias against shadow acne
                bias: wgpu::DepthBiasState
                {
                    constant: 2,
                    slope_scale: 2.0,
                    clamp: 0.0,
                },
            }),
            multisample: wgpu::MultisampleState
            {
                count: 1,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview_mask: None,
            cache: None,
        });

        self.pipeline = Some(render_pipeline);
    }

    pub fn re_create_shadow(&mut self, wgpu: &mut WGpu, bind_group_layouts: &[&BindGroupLayout], alpha_test: bool)
    {
        console_log!("recreating shadow pipeline");

        self.create_shadow(wgpu, bind_group_layouts, alpha_test);
    }

    pub fn new_depth_export(wgpu: &mut WGpu, name: &str, shader_source: &String, bind_group_layouts: &[&BindGroupLayout]) -> Pipeline
    {
        let shader;
        {
            let device = wgpu.device();

            // shader
            shader = device.create_shader_module(wgpu::ShaderModuleDescriptor
            {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(shader_source)).into(),
            });
        }

        // create pipe
        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment: false,
            additive: false,

            shader,
            pipeline: None,
            constants: vec![],
            fs_entry: "fs_main",
            outline: false,
        };

        pipe.create_depth_export(wgpu, bind_group_layouts);

        pipe
    }

    pub fn prepare_shader(shader_source: &String, max_lights: u32) -> String
    {
        let mut shader = shader_source.clone();

        shader = shader.replace("[MAX_LIGHTS]", format!("{}", max_lights).as_str());
        shader = shader.replace("[MAX_JOINTS]", format!("{}", MAX_JOINTS).as_str());
        shader = shader.replace("[MAX_MORPH_TARGETS]", format!("{}", MAX_MORPH_TARGETS).as_str());
        shader = shader.replace("[MAX_SHADOW_VIEWS]", format!("{}", MAX_SHADOW_VIEWS).as_str());

        shader
    }

    pub fn get(&self) -> &wgpu::RenderPipeline
    {
        self.pipeline.as_ref().unwrap()
    }

    pub fn create_std(&mut self, wgpu: &mut WGpu, bind_group_layouts: &[&BindGroupLayout], depth_stencil: bool, depth_compare: bool, depth_write: bool, reverse_z: bool, fragment_attachment: bool, samples: u32, polygon_mode: wgpu::PolygonMode)
    {
        let device = wgpu.device();
        let config = wgpu.surface_config();

        let layout_name = format!("{} Layout", self.name);
        let bind_group_layouts: Vec<Option<&BindGroupLayout>> = bind_group_layouts.iter().map(|l| Some(*l)).collect();
        let render_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor
        {
            label: Some(layout_name.as_str()),
            bind_group_layouts: &bind_group_layouts,
            ..Default::default()
        });

        // front to back is the default (reverse z flips the depth direction: near = 1, far = 0)
        let depth_compare_func = match (depth_compare, reverse_z)
        {
            (false, _) => wgpu::CompareFunction::Always,
            (true, false) => wgpu::CompareFunction::Less,
            (true, true) => wgpu::CompareFunction::Greater,
        };

        let mut depth_stencil_state = None;
        if depth_stencil
        {
            depth_stencil_state = Some(wgpu::DepthStencilState
            {
                format: texture::Texture::DEPTH_FORMAT,
                depth_write_enabled: Some(depth_write),
                depth_compare: Some(depth_compare_func),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            });
        }

        let fragment_targets = &[Some(wgpu::ColorTargetState
        {
            format: config.format,
            /*
            blend: Some(wgpu::BlendState
            {
                color: wgpu::BlendComponent::REPLACE,
                alpha: wgpu::BlendComponent::REPLACE,
            }),
            */
            blend: Some(wgpu::BlendState
            {
                color: wgpu::BlendComponent
                {
                    operation: wgpu::BlendOperation::Add,
                    src_factor: wgpu::BlendFactor::SrcAlpha,
                    dst_factor: if self.additive { wgpu::BlendFactor::One } else { wgpu::BlendFactor::OneMinusSrcAlpha },
                },
                // additive keeps the alpha below
                alpha: wgpu::BlendComponent
                {
                    operation: wgpu::BlendOperation::Add,
                    src_factor: if self.additive { wgpu::BlendFactor::Zero } else { wgpu::BlendFactor::SrcAlpha },
                    dst_factor: if self.additive { wgpu::BlendFactor::One } else { wgpu::BlendFactor::OneMinusSrcAlpha },
                },
                //alpha: wgpu::BlendComponent::REPLACE,
            }),
            write_mask: wgpu::ColorWrites::ALL,
        })];

        let constants: Vec<(&str, f64)> = self.constants.iter().map(|(name, value)| (name.as_str(), *value)).collect();

        let mut fragment_state = None;
        if fragment_attachment
        {
            fragment_state = Some(wgpu::FragmentState
            {
                module: &self.shader,
                entry_point: Some(self.fs_entry),
                targets: fragment_targets,
                compilation_options: wgpu::PipelineCompilationOptions { constants: &constants, ..Default::default() },
            });
        }

        let render_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor
        {
            label: Some(&self.name),
            layout: Some(&render_pipeline_layout),
            vertex: wgpu::VertexState
            {
                module: &self.shader,
                entry_point: Some(if self.outline { "vs_outline" } else { "vs_main" }),
                buffers:
                &[
                    Some(Vertex::desc()),
                    Some(Instance::desc())
                ],
                compilation_options: wgpu::PipelineCompilationOptions { constants: &constants, ..Default::default() },
            },
            fragment: fragment_state,
            primitive: wgpu::PrimitiveState
            {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                //cull_mode: Some(wgpu::Face::Back), // backface culling
                cull_mode: if self.outline { Some(wgpu::Face::Front) } else { None },
                polygon_mode,
                // Requires Features::DEPTH_CLIP_CONTROL
                unclipped_depth: false,
                // Requires Features::CONSERVATIVE_RASTERIZATION
                conservative: false,
            },
            depth_stencil: depth_stencil_state,
            multisample: wgpu::MultisampleState
            {
                count: samples,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview_mask: None,
            cache: None,
        });

        self.pipeline = Some(render_pipeline);
    }

    pub fn re_create_std(&mut self, wgpu: &mut WGpu, bind_group_layouts: &[&BindGroupLayout], depth_stencil: bool, depth_compare: bool, depth_write: bool, reverse_z: bool, fragment_attachment: bool, samples: u32, polygon_mode: wgpu::PolygonMode)
    {
        console_log!("recreating pipeline");

        self.create_std(wgpu, bind_group_layouts, depth_stencil, depth_compare, depth_write, reverse_z, fragment_attachment, samples, polygon_mode);
    }

    pub fn create_depth_export(&mut self, wgpu: &mut WGpu, bind_group_layouts: &[&BindGroupLayout])
    {
        // for converting depth buffer R32Float texture

        let device = wgpu.device();

        let layout_name = format!("{} Layout", self.name);

        let bind_group_layouts: Vec<Option<&BindGroupLayout>> = bind_group_layouts.iter().map(|l| Some(*l)).collect();
        let depth_export_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor
        {
            label: Some(layout_name.as_str()),
            bind_group_layouts: &bind_group_layouts,
            ..Default::default()
        });

        let depth_export_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor
        {
            label: Some("depth_export_pipeline"),
            layout: Some(&depth_export_pipeline_layout),
            vertex: wgpu::VertexState
            {
                module: &self.shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState
            {
                module: &self.shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState
                {
                    format: wgpu::TextureFormat::R32Float,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),

            primitive: wgpu::PrimitiveState
            {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },

            depth_stencil: None, // no depth test here
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        self.pipeline = Some(depth_export_pipeline);
    }

    pub fn re_create_depth_export(&mut self, wgpu: &mut WGpu, bind_group_layouts: &[&BindGroupLayout])
    {
        console_log!("recreating depth export pipeline");

        self.create_depth_export(wgpu, bind_group_layouts);
    }

    // fullscreen triangle pass rendering into a single color target (no depth) - used by the ssao passes
    // fs_entry selects the fragment entry point (the ssao shader module contains fs_main and fs_blur)
    pub fn new_fullscreen(wgpu: &mut WGpu, name: &str, shader_source: &String, bind_group_layouts: &[&BindGroupLayout], target_format: wgpu::TextureFormat, fs_entry: &str, reverse_z: bool) -> Pipeline
    {
        let shader;
        {
            let device = wgpu.device();

            shader = device.create_shader_module(wgpu::ShaderModuleDescriptor
            {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(shader_source)).into(),
            });
        }

        let mut pipe = Self
        {
            name: name.to_string(),
            fragment_attachment: true,
            additive: false,

            shader,
            pipeline: None,
            constants: vec![],
            fs_entry: "fs_main",
            outline: false,
        };

        pipe.create_fullscreen(wgpu, bind_group_layouts, target_format, fs_entry, reverse_z);

        pipe
    }

    pub fn create_fullscreen(&mut self, wgpu: &mut WGpu, bind_group_layouts: &[&BindGroupLayout], target_format: wgpu::TextureFormat, fs_entry: &str, reverse_z: bool)
    {
        let device = wgpu.device();

        let layout_name = format!("{} Layout", self.name);

        let bind_group_layouts: Vec<Option<&BindGroupLayout>> = bind_group_layouts.iter().map(|l| Some(*l)).collect();
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor
        {
            label: Some(layout_name.as_str()),
            bind_group_layouts: &bind_group_layouts,
            ..Default::default()
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor
        {
            label: Some(&self.name),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState
            {
                module: &self.shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState
            {
                module: &self.shader,
                entry_point: Some(fs_entry),
                targets: &[Some(wgpu::ColorTargetState
                {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions
                {
                    constants: &[("REVERSE_Z", if reverse_z { 1.0 } else { 0.0 })],
                    ..Default::default()
                },
            }),

            primitive: wgpu::PrimitiveState
            {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },

            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        self.pipeline = Some(pipeline);
    }

    pub fn re_create_fullscreen(&mut self, wgpu: &mut WGpu, bind_group_layouts: &[&BindGroupLayout], target_format: wgpu::TextureFormat, fs_entry: &str, reverse_z: bool)
    {
        console_log!("recreating fullscreen pipeline");

        self.create_fullscreen(wgpu, bind_group_layouts, target_format, fs_entry, reverse_z);
    }
}
