#![allow(dead_code)]

use std::cell::RefCell;
use std::mem;
use std::sync::{Arc, RwLock};

use nalgebra::{Matrix4, Point3, Vector3};
use wgpu::util::DeviceExt;

use crate::{console_warning, render_item_impl_default};
use crate::state::helper::render_item::RenderItem;
use crate::state::scene::instance::InstanceItem;
use crate::state::scene::node::{LocalBounds, Node};

use super::helper::buffer::create_empty_buffer;
use super::vertex_buffer::VERTEX_ATTRIBUTES_AMOUNT;
use super::wgpu::WGpu;

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Instance
{
    pub transform: [[f32; 4]; 4],
    pub color: [f32; 4],
    pub highlight: f32,
    pub locked: f32,
}

impl Instance
{
    const SHADER_LOCATION_START: u32 = VERTEX_ATTRIBUTES_AMOUNT as u32; // based on vertex input

    pub fn desc() -> wgpu::VertexBufferLayout<'static>
    {
        wgpu::VertexBufferLayout
        {
            array_stride: mem::size_of::<Instance>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes:
            &[
                // matrix needs to be split into 4 times float32x4
                // ***** transformation *****
                wgpu::VertexAttribute
                {
                    offset: 0,
                    shader_location: Self::SHADER_LOCATION_START,
                    format: wgpu::VertexFormat::Float32x4,
                },
                wgpu::VertexAttribute
                {
                    offset: mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
                    shader_location: Self::SHADER_LOCATION_START + 1,
                    format: wgpu::VertexFormat::Float32x4,
                },
                wgpu::VertexAttribute
                {
                    offset: mem::size_of::<[f32; 8]>() as wgpu::BufferAddress,
                    shader_location: Self::SHADER_LOCATION_START + 2,
                    format: wgpu::VertexFormat::Float32x4,
                },
                wgpu::VertexAttribute
                {
                    offset: mem::size_of::<[f32; 12]>() as wgpu::BufferAddress,
                    shader_location: Self::SHADER_LOCATION_START + 3,
                    format: wgpu::VertexFormat::Float32x4,
                },

                // ***** color *****
                wgpu::VertexAttribute
                {
                    offset: mem::size_of::<[f32; 16]>() as wgpu::BufferAddress,
                    shader_location: Self::SHADER_LOCATION_START + 4,
                    format: wgpu::VertexFormat::Float32x4,
                },

                // ***** highlight *****
                wgpu::VertexAttribute
                {
                    offset: mem::size_of::<[f32; 20]>() as wgpu::BufferAddress,
                    shader_location: Self::SHADER_LOCATION_START + 5,
                    format: wgpu::VertexFormat::Float32,
                },

                // ***** locked *****
                wgpu::VertexAttribute
                {
                    offset: mem::size_of::<[f32; 21]>() as wgpu::BufferAddress,
                    shader_location: Self::SHADER_LOCATION_START + 6,
                    format: wgpu::VertexFormat::Float32,
                },
            ],
        }
    }
}

pub struct InstanceBuffer
{
    pub name: String,
    pub count: u32,
    buffer: wgpu::Buffer,

    pub transformations: Vec::<Matrix4::<f32>>,
    pub data: Vec<Instance>, // what the buffer holds - the per instance culling copies the visible ones into a buffer per camera

    pub bounding_sphere: Option<(Point3::<f32>, f32)>, // all instances - frustum culling and depth sorting
    pub instance_spheres: Vec<(Point3::<f32>, f32)>, // per instance (world) - only with INSTANCE_CULLING_MIN instances and more, empty: drawn as a whole
    pub bounding_box: Option<(Point3<f32>, Point3<f32>)>, // all instances - occlusion culling
    pub bounding_box_dirty: bool, // instances or meshes changed since the box was built
    sphere_bounds: Option<LocalBounds>, // what the sphere was built from
    sphere_merges: usize, // single instances grown in since the last full build
}

crate::render_item_send_sync!(InstanceBuffer);

impl RenderItem for InstanceBuffer
{
    render_item_impl_default!();

    fn gpu_usage(&self) -> u64
    {
        self.buffer.size()
    }
}

// nodes with this many instances or more are culled per instance against the camera frustum (render: the visible ones go into a buffer per camera)
pub const INSTANCE_CULLING_MIN: usize = 16;

// the sphere of one instance (from the local mesh box) - a bit bigger: material shader vertex hooks move the vertices (wind, bending grass)
fn instance_sphere(mesh_box: &parry3d::bounding_volume::Aabb, transform: &Matrix4<f32>) -> (Point3<f32>, f32)
{
    let scale = crate::helper::math::extract_scale_from_transform(transform);
    let (mins, maxs) = (Vector3::new(mesh_box.mins.x, mesh_box.mins.y, mesh_box.mins.z), Vector3::new(mesh_box.maxs.x, mesh_box.maxs.y, mesh_box.maxs.z));
    let radius = ((maxs - mins) / 2.0).component_mul(&scale).norm();
    let center = transform.transform_point(&Point3::from((mins + maxs) / 2.0));

    (center, radius * 1.1 + 0.5)
}

impl InstanceBuffer
{
    pub fn new(wgpu: &mut WGpu, name: &str, instances: &Vec<Arc<RwLock<InstanceItem>>>) -> InstanceBuffer
    {
        let mut instance_buffer = InstanceBuffer
        {
            name: name.to_string(),
            count: instances.len() as u32,
            buffer: create_empty_buffer(wgpu),
            transformations: Vec::with_capacity(instances.len()),
            data: vec![],

            bounding_sphere: None,
            instance_spheres: vec![],
            bounding_box: None,
            bounding_box_dirty: true,
            sphere_bounds: None,
            sphere_merges: 0,
        };

        instance_buffer.to_buffer(wgpu, instances);

        instance_buffer
    }

    pub fn to_buffer(&mut self, wgpu: &mut WGpu, instances: &Vec<Arc<RwLock<InstanceItem>>>)
    {
        //console_log!("update all instances");

        self.transformations = Vec::with_capacity(instances.len());

        let buffer_data = instances.iter().map(|instance|
        {
            let instance = instance.read().unwrap();
            //let instance = instance.read().unwrap();
            let transform = instance.get_cached_world_transform();
            let alpha = instance.get_cached_alpha();
            let locked = instance.get_cached_is_locked();
            let instance_data = instance.get_data();

            let mut color = instance_data.color.clone();
            color.w = alpha;

            self.transformations.push(transform);

            Instance
            {
                transform: transform.into(),
                color: color.into(),
                highlight: f32::from(instance_data.highlight),
                locked: f32::from(locked),
            }
        }).collect::<Vec<_>>();

        self.buffer = wgpu.device().create_buffer_init
        (
            &wgpu::util::BufferInitDescriptor
            {
                label: Some(&self.name),
                contents: bytemuck::cast_slice(&buffer_data),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            }
        );

        self.count = instances.len() as u32;
        self.data = buffer_data;
    }

    // Update all instance data in-place via queue.write_buffer (no GPU buffer reallocation).
    // Only call when instance count has NOT changed.
    pub fn write_all_to_buffer(&mut self, wgpu: &mut WGpu, instances: &Vec<Arc<RwLock<InstanceItem>>>)
    {
        self.transformations.clear();
        self.transformations.reserve(instances.len());

        let buffer_data = instances.iter().map(|instance|
        {
            let instance = instance.read().unwrap();
            let transform = instance.get_cached_world_transform();
            let alpha = instance.get_cached_alpha();
            let locked = instance.get_cached_is_locked();
            let instance_data = instance.get_data();

            let mut color = instance_data.color.clone();
            color.w = alpha;

            self.transformations.push(transform);

            Instance
            {
                transform: transform.into(),
                color: color.into(),
                highlight: f32::from(instance_data.highlight),
                locked: f32::from(locked),
            }
        }).collect::<Vec<_>>();

        wgpu.queue_mut().write_buffer
        (
            &self.buffer,
            0,
            bytemuck::cast_slice(&buffer_data),
        );

        self.data = buffer_data;
    }

    pub fn update_buffer(&mut self, wgpu: &mut WGpu, instance: &InstanceItem, index: usize)
    {
        //console_log!("update instance");

        if index + 1 > self.count as usize
        {
            console_warning!("index {} out of range {} lights are supported", index, self.count);
            return;
        }

        let transform = instance.get_cached_world_transform();
        let alpha = instance.get_cached_alpha();
        let locked = instance.get_cached_is_locked();
        let instance_data = instance.get_data();

        let mut color = instance_data.color.clone();
        color.w = alpha;

        let data = Instance
        {
            transform: transform.into(),
            color: color.into(),
            highlight: f32::from(instance_data.highlight),
            locked: f32::from(locked),
        };

        self.transformations[index] = transform;
        if let Some(kept) = self.data.get_mut(index) { *kept = data; }

        wgpu.queue_mut().write_buffer
        (
            &self.buffer,
            (index * mem::size_of::<Instance>()) as wgpu::BufferAddress,
            bytemuck::bytes_of(&data),
        );
    }

    pub fn update_buffer_range(&mut self, wgpu: &mut WGpu, instances: &Vec<RefCell<InstanceItem>>, range: std::ops::Range<usize>)
    {
        if range.start + 1 > self.count as usize
        {
            console_warning!("index {} out of range {} lights are supported", range.start, self.count);
            return;
        }

        let slice = &instances[range.clone()];

        let mut i = range.start;
        let buffer_data = slice.iter().map(|instance|
        {
            let instance = instance.borrow();
            let transform = instance.get_cached_world_transform();
            let alpha = instance.get_cached_alpha();
            let locked = instance.get_cached_is_locked();
            let instance_data = instance.get_data();

            let mut color = instance_data.color.clone();
            color.w = alpha;

            self.transformations[i] = transform;

            i += 1;

            Instance
            {
                transform: transform.into(),
                color: color.into(),
                highlight: f32::from(instance_data.highlight),
                locked: f32::from(locked),
            }
        }).collect::<Vec<_>>();

        wgpu.queue_mut().write_buffer
        (
            &self.buffer,
            (range.start * mem::size_of::<Instance>()) as wgpu::BufferAddress,
            bytemuck::cast_slice(&buffer_data),
        );

        if range.end <= self.data.len() { self.data[range].copy_from_slice(&buffer_data); }
    }

    // Built in full when all instances or the meshes changed, single changes only grow it - until they add up to the instance count.
    pub fn update_bounding_sphere(&mut self, bounds: LocalBounds, all_changed: bool, changed: &[usize])
    {
        // the skin sphere moves with the animation, without any instance change
        let rebuild = all_changed
            || bounds.skin_sphere.is_some()
            || self.sphere_bounds != Some(bounds)
            || self.sphere_merges + changed.len() >= self.transformations.len();

        if rebuild
        {
            self.bounding_sphere = Node::grow_instance_bounding_sphere(&bounds, None, self.transformations.iter());
            self.sphere_bounds = Some(bounds);
            self.sphere_merges = 0;
            self.bounding_box_dirty = true;
        }
        else if !changed.is_empty()
        {
            self.bounding_sphere = Node::grow_instance_bounding_sphere(&bounds, self.bounding_sphere, changed.iter().filter_map(|&index| self.transformations.get(index)));
            self.sphere_merges += changed.len();
            self.bounding_box_dirty = true;
        }

        // per instance spheres: not for skinned meshes (the skin moves without an instance change) and only for many instances
        match bounds.mesh_box.as_ref().filter(|_| bounds.skin_sphere.is_none() && self.transformations.len() >= INSTANCE_CULLING_MIN)
        {
            Some(mesh_box) =>
            {
                if rebuild || self.instance_spheres.len() != self.transformations.len()
                {
                    self.instance_spheres = self.transformations.iter().map(|transform| instance_sphere(mesh_box, transform)).collect();
                }
                else
                {
                    for &index in changed
                    {
                        if let Some(transform) = self.transformations.get(index) { self.instance_spheres[index] = instance_sphere(mesh_box, transform); }
                    }
                }
            },
            None => self.instance_spheres.clear(),
        }
    }

    pub fn get_buffer(&self) -> &wgpu::Buffer
    {
        &self.buffer
    }

    pub fn get_count(&self) -> u32
    {
        self.count
    }
}
