#![allow(dead_code)]

use std::{cell::RefCell, collections::{HashMap, VecDeque}, fmt, rc::Rc, sync::{Arc, RwLock}};
use web_time::Instant;

use nalgebra::{Point3, Vector3};
use serde::{de::{MapAccess, Visitor}, ser::SerializeMap, Deserialize, Deserializer, Serialize, Serializer};

use crate::{component_downcast_mut, console_log, console_warning, helper::{self, change_tracker::ChangeTracker, concurrency::{execution_queue::{ExecutionQueue, ExecutionQueueItem}, thread::spawn_thread}}, impl_arc_rwbox_map_serializer, input::input_manager::InputManager, output::audio_device::AudioDeviceItem, resources::resources::{load_binary, load_binary_async}, state::{project::project::{ProjectData, SceneLoadingStatus, SceneLoadingStatusItem}, resources::{utilities::resource_utils::play_and_forget_sound, mesh_resource::{MeshResource, MeshResourceItem}, sound_source::{SoundSource, SoundSourceItem, canonical_sound_path}, texture::{Texture, TextureItem}}, scene::{components::{material::Material, mesh::Mesh, sound::Sound}, scene::{Scene, SceneLoadState}}}};

use super::scene::{camera_controller::camera_controller::CameraControllerBox, components::{component::{Component, ComponentItem}, material::TextureType}, loader::loader::load_texture, scene::SceneItem, scene_controller::scene_controller::SceneControllerBox};

pub type StateItem = Rc<RefCell<State>>;

pub const FPS_CHART_VALUES: usize = 100;
pub const DEFAULT_MAX_TEXTURE_RESOLUTION: u32 = 16384;
pub const DEFAULT_MAX_SUPPORTED_TEXTURE_RESOLUTION: u32 = 4096;

pub const DEFAULT_SHADOW_MAP_SIZE: u32 = 2048;
pub const DEFAULT_SHADOW_MAX_DISTANCE: f32 = 100.0;

pub const DEFAULT_SSAO_RADIUS: f32 = 0.5;
pub const DEFAULT_SSAO_BIAS: f32 = 0.025;
pub const DEFAULT_SSAO_STRENGTH: f32 = 1.0;

pub const DEFAULT_XRAY_ALPHA: f32 = 0.5;

pub const DEFAULT_FOG_COLOR: Vector3<f32> = Vector3::new(0.6, 0.7, 0.8);
pub const DEFAULT_FOG_DENSITY: f32 = 0.02;

pub const REFERENCE_UPDATE_FRAMES: f32 = 60.0;

pub const ENGINE_INTERNAL_TAG_PREFX: &str = "__internal_";
pub const ENGINE_INTERNAL_TAG: &str = "__internal_engine";

pub fn get_delta_t(frame_scale: f32) -> f32
{
    frame_scale / REFERENCE_UPDATE_FRAMES
}

pub struct RenderingAdapterFeatures
{
    pub name: String,
    pub driver: String,
    pub driver_info: String,
    pub backend: String,

    pub storage_buffer_array_support: bool,
    pub wireframe_mode_support: bool,
    pub occlusion_culling_support: bool, // compute shaders + indirect draws (not available on WebGL)
    pub ssao_support: bool, // textureLoad on depth textures is not supported by naga's GLSL backend (WebGL/GL)
    pub max_msaa_samples: u32,
    pub max_texture_resolution: u32,
    pub max_supported_texture_resolution: u32
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentModeSetting
{
    VSync,     // Fifo: vblank-paced, tear-free
    FastVSync, // Mailbox: tear-free, no CPU stall on acquire
    VSyncOff,  // Immediate: may tear, uncapped
}

// saved with the project - except the debug views and the window state
#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Rendering
{
    pub clear_color: ChangeTracker<Vector3<f32>>,
    pub present_mode: ChangeTracker<PresentModeSetting>,
    // one frame in flight instead of two: less input lag, but cpu and gpu work one after the other - needs headroom, else vsync drops to half the refresh rate
    pub low_latency: ChangeTracker<bool>,

    // window state (the run modes toggle it), not a project setting
    #[serde(skip)]
    pub fullscreen: ChangeTracker<bool>,
    pub msaa: ChangeTracker<u32>,

    pub shadow: ChangeTracker<bool>,
    pub shadow_map_resolution: ChangeTracker<u32>,
    pub shadow_max_distance: f32,
    pub translucent_shadows: bool, // particles with translucent shadows - off: they cast hard ones
    pub particle_lighting: bool, // particles (emitter "lit") take the light of the scene - off: all unlit
    pub particle_shadows: bool, // lit particles get darker in the shadows (emitter "receive shadows")

    pub ssao: bool,
    pub ssao_half_res: bool,
    pub ssao_radius: f32,
    pub ssao_bias: f32,
    pub ssao_strength: f32,

    // distance based fog (world space)
    pub fog: bool,
    pub fog_color: Vector3<f32>,
    pub fog_density: f32,
    // linear from start to end (world distance) when end > start - else exponential by the density
    pub fog_start: f32,
    pub fog_end: f32,

    pub distance_sorting: bool,
    pub frustum_culling: bool,
    pub occlusion_culling: bool,
    pub create_mipmaps: bool,
    pub max_texture_resolution: Option<u32>,

    // reverse z depth buffer (near = 1, far = 0): near-uniform depth precision, less z-fighting
    pub reverse_z: bool,

    #[serde(skip)]
    pub debug: RenderingDebug,
}

// debug views - not saved with the project
pub struct RenderingDebug
{
    pub wireframe_mode: bool,

    // debug rendering of the culling bounding volumes (lines)
    pub draw_bounding_boxes: bool,
    pub draw_bounding_spheres: bool,

    // debug rendering of the physics colliders and character capsules (lines)
    pub draw_physics_volumes: bool,

    // debug rendering of the lights (icons) and cameras (frustums)
    pub draw_light_camera_volumes: bool,

    // editor internal lights and cameras are drawn too - mirrors "show internal entries", set by the editor every frame
    pub debug_volumes_show_internal: bool,

    pub xray_mode: bool,
    pub xray_alpha: f32,
}

impl Default for RenderingDebug
{
    fn default() -> Self
    {
        RenderingDebug
        {
            wireframe_mode: false,

            draw_bounding_boxes: false,
            draw_bounding_spheres: false,
            draw_physics_volumes: false,
            // only the editor shows them - exports without it have no way to turn them off
            draw_light_camera_volumes: cfg!(feature = "editor"),
            debug_volumes_show_internal: false,

            xray_mode: false,
            xray_alpha: DEFAULT_XRAY_ALPHA,
        }
    }
}

impl Default for Rendering
{
    fn default() -> Self
    {
        Rendering
        {
            clear_color: ChangeTracker::new(Vector3::<f32>::new(0.0, 0.0, 0.0)),
            present_mode: ChangeTracker::new(PresentModeSetting::VSync),
            low_latency: ChangeTracker::new(false),

            fullscreen: ChangeTracker::new(false),
            msaa: ChangeTracker::new(8),
            shadow: ChangeTracker::new(true),
            shadow_map_resolution: ChangeTracker::new(DEFAULT_SHADOW_MAP_SIZE),
            shadow_max_distance: DEFAULT_SHADOW_MAX_DISTANCE,
            translucent_shadows: true,
            particle_lighting: true,
            particle_shadows: true,

            ssao: true,
            ssao_half_res: false,
            ssao_radius: DEFAULT_SSAO_RADIUS,
            ssao_bias: DEFAULT_SSAO_BIAS,
            ssao_strength: DEFAULT_SSAO_STRENGTH,

            fog: false,
            fog_color: DEFAULT_FOG_COLOR,
            fog_density: DEFAULT_FOG_DENSITY,
            fog_start: 0.0,
            fog_end: 0.0,

            distance_sorting: true,
            frustum_culling: true,
            occlusion_culling: true,
            create_mipmaps: true,
            max_texture_resolution: None,

            reverse_z: true,

            debug: RenderingDebug::default(),
        }
    }
}

impl Rendering
{
    // takes over the saved settings, the debug views and the window state stay as they are
    pub fn apply_settings(&mut self, settings: Rendering, adapter: &RenderingAdapterFeatures)
    {
        fn set_changed<T: PartialEq>(tracker: &mut ChangeTracker<T>, value: T)
        {
            if *tracker.get_ref() != value
            {
                tracker.set(value);
            }
        }

        set_changed(&mut self.clear_color, *settings.clear_color.get_ref());
        set_changed(&mut self.present_mode, *settings.present_mode.get_ref());
        set_changed(&mut self.low_latency, *settings.low_latency.get_ref());
        set_changed(&mut self.msaa, (*settings.msaa.get_ref()).clamp(1, adapter.max_msaa_samples.max(1)));
        set_changed(&mut self.shadow, *settings.shadow.get_ref());
        set_changed(&mut self.shadow_map_resolution, (*settings.shadow_map_resolution.get_ref()).min(adapter.max_texture_resolution));
        self.shadow_max_distance = settings.shadow_max_distance;
        self.translucent_shadows = settings.translucent_shadows;
        self.particle_lighting = settings.particle_lighting;
        self.particle_shadows = settings.particle_shadows;

        self.ssao = settings.ssao;
        self.ssao_half_res = settings.ssao_half_res;
        self.ssao_radius = settings.ssao_radius;
        self.ssao_bias = settings.ssao_bias;
        self.ssao_strength = settings.ssao_strength;

        self.fog = settings.fog;
        self.fog_color = settings.fog_color;
        self.fog_density = settings.fog_density;
        self.fog_start = settings.fog_start;
        self.fog_end = settings.fog_end;

        self.distance_sorting = settings.distance_sorting;
        self.frustum_culling = settings.frustum_culling;
        self.occlusion_culling = settings.occlusion_culling;
        self.create_mipmaps = settings.create_mipmaps;
        self.max_texture_resolution = settings.max_texture_resolution.map(|res| res.min(adapter.max_texture_resolution));

        self.reverse_z = settings.reverse_z;
    }
}

// saved with the project - only a build without the editor applies it, the editor keeps its own window
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct WindowSettings
{
    pub fullscreen: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseCapture
{
    #[default]
    Always,
    Fullscreen,
    Never,
}

// saved with the project - only a build without the editor applies it, the editor play mode keeps its own
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct InputSettings
{
    pub mouse_capture: MouseCapture,
}

pub struct SupportedFileTypes
{
    pub objects: Vec<String>,
    pub scenes: Vec<String>,
    pub textures: Vec<String>,
    pub materials: Vec<String>,
    pub sounds: Vec<String>,
}

impl Default for SupportedFileTypes
{
    fn default() -> Self
    {
        Self
        {
             objects: vec![String::from("obj"), String::from("gltf"), String::from("glb")],
             scenes: vec![String::from("scene")],
             textures: vec![String::from("jpg"), String::from("jpeg"), String::from("png"), String::from("webp")],
             materials: vec![String::from("mat")],
             sounds: vec![String::from("ogg"), String::from("mp3"), String::from("wav")],
        }
    }
}

// the engine update split up (ms, all active scenes) - physics stays in physics_update_time
#[derive(Default, Clone, Copy, Debug)]
pub struct UpdateTimes
{
    pub controllers_pre: f32,
    pub nodes: f32, // node update: components, animations
    pub skins: f32, // skinned bounding volumes
    pub controllers_physics: f32, // controllers after physics (vehicles, characters)
    pub cameras: f32, // camera controllers
    pub controllers_post: f32,
    pub scene_other: f32, // node checks, observers, sound listeners, deletes
    pub render_state: f32, // global render data
    pub render_materials: f32, // textures, materials, pipelines
    pub render_nodes: f32, // node render items: transforms, instance buffers
    pub render_particles: f32,
    pub render_other: f32, // debug volumes, image saving, the rest of the render items update
    pub physics_sync: f32, // physics (part of physics_update_time): scene -> physics world
    pub physics_step: f32, // the solver steps
    pub physics_apply: f32, // dynamic bodies -> scene
}

// the engine render (cpu: encoding the passes) split up (ms, all scenes)
#[derive(Default, Clone, Copy, Debug)]
pub struct RenderTimes
{
    pub notify: f32, // before / after render observers of all nodes
    pub prep: f32, // the render items of all nodes: materials, meshes, groups
    pub shadows: f32, // all shadow views
    pub cull: f32, // per camera: layer + frustum culling, sorting
    pub passes: f32, // per camera: depth, hzb, ssao, color, particles
    pub results: f32, // visibility results, stats
}

impl UpdateTimes
{
    // the scene's part and the render items' part
    pub fn scene(&self) -> f32
    {
        self.controllers_pre + self.nodes + self.skins + self.controllers_physics + self.cameras + self.controllers_post + self.scene_other
    }

    pub fn render(&self) -> f32
    {
        self.render_state + self.render_materials + self.render_nodes + self.render_particles + self.render_other
    }
}

// ms since start, start moves on to now
pub fn take_elapsed_ms(start: &mut Instant) -> f32
{
    let now = Instant::now();
    let ms = now.duration_since(*start).as_secs_f32() * 1000.0;
    *start = now;
    ms
}

pub struct Statistics
{
    pub draw_calls: u32,
    pub occlusion_culled_objects: u32, // objects culled by the gpu occlusion check (async readback - a few frames behind)
    pub frustum_culled_objects: u32,   // objects dropped by the cpu frustum culling
    pub fps_timer: Instant,
    pub last_time: u128,
    pub fps: u32,
    pub last_fps: u32,
    pub last_fps_1_percent_low: u32, //1% low
    pub fps_cpu_absolute: u32,
    pub fps_gpu_absolute: Option<u32>, // None if the adapter does not support timestamp queries
    pub fps_average_chart: VecDeque<u32>,
    pub fps_1_percent_low_chart: VecDeque<u32>,

    pub frame_update_time: u128, // micros
    pub frame_scale: f32,

    pub frame_time: f32, // in ms
    pub frame_times: VecDeque<f32>, // micros (only last second)

    pub engine_update_time: f32,
    pub engine_render_time: f32,
    pub update_times: UpdateTimes,
    pub render_times: RenderTimes,

    pub physics_update_time: f32,

    pub app_update_time: f32,

    pub editor_update_time: f32,

    pub egui_update_time: f32,
    pub editor_ui_time: f32,
    pub app_ui_time: f32,
    pub egui_render_time: f32,

    pub shadow_views: u32,
    pub shadow_draw_calls: u32,

    pub particles: u32, // drawn this frame
    pub particle_emitters: u32,

    pub gpu_shadow_time: Option<f32>,
    pub gpu_depth_time: Option<f32>,
    pub gpu_ssao_time: Option<f32>,
    pub gpu_color_time: Option<f32>,
    pub gpu_hzb_time: Option<f32>,
    pub gpu_egui_time: Option<f32>,

    pub frame: u64,
}

pub struct InputOutput
{
    pub input_manager: InputManager,
    pub audio_device: AudioDeviceItem,
}

#[derive(Default)]
pub struct Resources
{
    pub textures: HashMap<String, TextureItem>,
    pub sound_sources: HashMap<String, SoundSourceItem>,
    pub mesh_resources: HashMap<String, MeshResourceItem>,
}

impl_arc_rwbox_map_serializer!(TexturesSerializer, String, Texture);
impl_arc_rwbox_map_serializer!(SoundSourcesSerializer, String, SoundSource);
impl_arc_rwbox_map_serializer!(MeshResourcesSerializer, String, MeshResource);

impl Serialize for Resources
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer
    {
        let mut map = serializer.serialize_map(None)?;

        map.serialize_entry("textures", &TexturesSerializer { map: &self.textures },)?;
        map.serialize_entry("sound_sources", &SoundSourcesSerializer { map: &self.sound_sources },)?;
        map.serialize_entry("mesh_resources", &MeshResourcesSerializer { map: &self.mesh_resources },)?;

        map.end()
    }
}

impl<'de> Deserialize<'de> for Resources
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de>
    {
        struct ResourcesVisitor;

        impl<'de> Visitor<'de> for ResourcesVisitor
        {
            type Value = Resources;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result
            {
                formatter.write_str("struct Resources")
            }

            fn visit_map<V>(self, mut map: V) -> Result<Resources, V::Error>
            where V: MapAccess<'de>
            {
                let mut resources: Resources = Resources::default();

                while let Some(key) = map.next_key::<String>()?
                {
                    match key.as_str()
                    {
                       "textures" =>
                       {
                            let temp_map: HashMap<String, Texture> = map.next_value()?;
                            resources.textures = temp_map.into_iter().map(|(k, v)| (k, Arc::new(RwLock::new(Box::new(v))))).collect();
                        }
                        "sound_sources" =>
                        {
                            let temp_map: HashMap<String, SoundSource> = map.next_value()?;
                            resources.sound_sources = temp_map.into_iter().map(|(k, v)| (k, Arc::new(RwLock::new(Box::new(v))))).collect();
                        }
                        "mesh_resources" =>
                        {
                            let temp_map: HashMap<String, MeshResource> = map.next_value()?;
                            resources.mesh_resources = temp_map.into_iter().map(|(k, v)| (k, Arc::new(RwLock::new(Box::new(v))))).collect();
                        }
                        _ =>
                        {
                            // ignore
                            let _: serde::de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                Ok(resources)
            }
        }

        deserializer.deserialize_map(ResourcesVisitor)
    }
}

#[derive(Serialize, Deserialize)]
pub struct Debug
{
    pub save_image: bool,
    pub save_depth_pass_image: bool,
    pub save_depth_buffer_image: bool,
    pub save_hzb_image: bool,

    pub save_screenshot: bool,

    pub show_depth_pass_image: Option<u32>,
    pub show_depth_buffer_image: Option<u32>,
    pub show_hzb_image: Option<u32>,

    pub highlight_visible_occlusions: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RunMode
{
    Stopped,
    Edit,
    Simulate,
    Play,
}

impl RunMode
{
    // scenes, nodes, animations and rendering states are updated
    pub fn updates_engine(&self) -> bool
    {
        *self > RunMode::Stopped
    }

    pub fn runs_physics(&self) -> bool
    {
        *self >= RunMode::Simulate
    }

    // scene controllers (character controller, ...) - they read input and move the avatar
    pub fn runs_game_logic(&self) -> bool
    {
        *self == RunMode::Play
    }

    // simulate and play are the modes a stop button can return to edit from
    pub fn is_running(&self) -> bool
    {
        self.runs_physics()
    }

    pub fn name(&self) -> &'static str
    {
        match self
        {
            RunMode::Stopped => "Stopped",
            RunMode::Edit => "Edit",
            RunMode::Simulate => "Simulate",
            RunMode::Play => "Play",
        }
    }
}

pub struct State
{
    pub project: ProjectData,

    pub rendering_adapter: RenderingAdapterFeatures,
    pub rendering: Rendering,
    pub window: WindowSettings,
    pub input: InputSettings,

    pub io: InputOutput,

    pub resources: Resources,

    pub main_thread_execution_queue: ExecutionQueueItem,

    pub run_mode: RunMode,

    // freezes the running mode without changing it - resuming continues where it stopped
    pub pause: bool,

    // the game paused itself (its pause menu): frozen like pause, but the game cameras stay on screen and the editor does not come back
    pub game_pause: bool,

    // the game hides the cursor now (driving) - over the mouse capture setting and its release by Esc / focus loss (builds without the editor)
    pub hide_cursor: bool,

    pub exit: bool,

    // the game asks to end its run (a Quit in its menu): the editor goes back to edit mode, without the editor the app exits
    pub stop_request: bool,

    pub scenes: Vec<SceneItem>,

    // scenes the loader finished / unload_scene emptied since the last frame (App::scene_loaded, App::scene_unloaded)
    pub loaded_scenes: Vec<u32>,
    pub unloaded_scenes: Vec<u32>,

    // what the scene loader works on right now - for loading screens
    pub scene_loading: SceneLoadingStatusItem,

    // activated before their content was there - they get the run mode change once loaded
    activated_while_loading: Vec<u32>,

    pub oneshot_sounds: Vec<Sound>,

    pub registered_components: Vec<(String, bool, fn(&str) -> ComponentItem)>,
    pub registered_camera_controller: Vec<(String, fn() -> CameraControllerBox)>,
    pub registered_scene_controller: Vec<(String, fn() -> SceneControllerBox)>,

    pub supported_file_types: SupportedFileTypes,

    pub in_focus: bool,

    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,

    pub debug: Debug,

    pub stats: Statistics,
}

impl State
{
    pub fn new(audio_device: AudioDeviceItem) -> State
    {
        let mut components: Vec<(String, bool, fn(&str) -> ComponentItem)> = vec![];

        components.push(("Alpha".to_string(), crate::state::scene::components::alpha::Alpha::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::alpha::Alpha::new(name, 1.0)))) }));
        components.push(("Material".to_string(), crate::state::scene::components::material::Material::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::material::Material::new(name)))) }));
        //components.push(("Mesh".to_string(), crate::state::scene::components::mesh::Mesh::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::mesh::Mesh::new_plane( name, x0, x1, x2, x3)))) }));
        components.push(("Transform".to_string(), crate::state::scene::components::transformation::Transformation::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::transformation::Transformation::identity(name)))) }));
        components.push(("Transform Animation".to_string(), crate::state::scene::components::transformation_animation::TransformationAnimation::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::transformation_animation::TransformationAnimation::new_empty(name)))) }));
        components.push(("Morph Target Animation".to_string(), crate::state::scene::components::morph_target_animation::MorphTargetAnimation::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::morph_target_animation::MorphTargetAnimation::new_empty(name)))) }));
        components.push(("Animation Blending".to_string(), crate::state::scene::components::animation_blending::AnimationBlending::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::animation_blending::AnimationBlending::new_empty(name)))) }));
        components.push(("Sound".to_string(), crate::state::scene::components::sound::Sound::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::sound::Sound::new_empty(name)))) }));
        components.push(("Delay".to_string(), crate::state::scene::components::delay::Delay::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::delay::Delay::new_empty(name)))) }));
        components.push(("Look At".to_string(), crate::state::scene::components::look_at::LookAt::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::look_at::LookAt::new_empty(name)))) }));
        components.push(("Two Bone IK".to_string(), crate::state::scene::components::two_bone_ik::TwoBoneIk::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::two_bone_ik::TwoBoneIk::new_empty(name)))) }));
        components.push(("Particle Emitter".to_string(), crate::state::scene::components::particle_emitter::ParticleEmitter::instantiable(), |name| { Arc::new(RwLock::new(Box::new(crate::state::scene::components::particle_emitter::ParticleEmitter::new_empty(name)))) }));

        let mut cam_controller: Vec<(String, fn() -> CameraControllerBox)> = vec![];
        cam_controller.push(("Fly Controller".to_string(), || { Box::new(crate::state::scene::camera_controller::fly_controller::FlyController::default()) }));
        cam_controller.push(("Pan Controller".to_string(), || { Box::new(crate::state::scene::camera_controller::pan_controller::PanController::default()) }));
        cam_controller.push(("Target Rotation Controller".to_string(), || { Box::new(crate::state::scene::camera_controller::target_rotation_controller::TargetRotationController::default()) }));
        cam_controller.push(("Path Controller".to_string(), || { Box::new(crate::state::scene::camera_controller::path_controller::PathController::default()) }));

        let mut scene_controller: Vec<(String, fn() -> SceneControllerBox)> = vec![];
        scene_controller.push(("Character Controller".to_string(), || { Box::new(crate::state::scene::scene_controller::char_controller::CharacterController::default()) }));
        scene_controller.push(("Vehicle Controller".to_string(), || { Box::new(crate::state::scene::scene_controller::vehicle_controller::VehicleController::default()) }));

        Self
        {
            project: ProjectData::default(),
            rendering_adapter: RenderingAdapterFeatures
            {
                name: String::new(),
                driver: String::new(),
                driver_info: String::new(),
                backend: String::new(),
                storage_buffer_array_support: false,
                wireframe_mode_support: false,
                occlusion_culling_support: false,
                ssao_support: false,
                max_msaa_samples: 1,
                max_texture_resolution: DEFAULT_MAX_TEXTURE_RESOLUTION,
                max_supported_texture_resolution: DEFAULT_MAX_SUPPORTED_TEXTURE_RESOLUTION
            },

            rendering: Rendering::default(),
            window: WindowSettings::default(),
            input: InputSettings::default(),

            io: InputOutput
            {
                input_manager: InputManager::new(),
                audio_device,
            },

            resources: Resources
            {
                textures: HashMap::new(),
                sound_sources: HashMap::new(),
                mesh_resources: HashMap::new(),
            },

            main_thread_execution_queue: Arc::new(RwLock::new(ExecutionQueue::new())),

            // a build without the editor just runs - the editor switches to edit on init
            run_mode: RunMode::Play,
            pause: false,
            game_pause: false,
            hide_cursor: false,
            exit: false,
            stop_request: false,

            scenes: vec![],

            loaded_scenes: vec![],
            unloaded_scenes: vec![],

            scene_loading: Arc::new(RwLock::new(SceneLoadingStatus::default())),

            activated_while_loading: vec![],

            oneshot_sounds: vec![],

            registered_components: components,
            registered_camera_controller: cam_controller,
            registered_scene_controller: scene_controller,

            supported_file_types: SupportedFileTypes::default(),

            in_focus: true,

            width: 0,
            height: 0,
            scale_factor: 1.0,

            debug: Debug
            {
                save_image: false,
                save_depth_pass_image: false,
                save_depth_buffer_image: false,
                save_hzb_image: false,

                save_screenshot: false,

                show_depth_pass_image: None,
                show_depth_buffer_image: None,
                show_hzb_image: None,

                highlight_visible_occlusions: false,
            },

            stats: Statistics
            {
                draw_calls: 0,
                occlusion_culled_objects: 0,
                frustum_culled_objects: 0,
                fps_timer: Instant::now(),
                last_time: 0,
                fps: 0,
                last_fps: 0,
                last_fps_1_percent_low: 0,
                fps_cpu_absolute: 0,
                fps_gpu_absolute: None,
                fps_average_chart: VecDeque::from(vec![0; 100]),
                fps_1_percent_low_chart: VecDeque::from(vec![0; 100]),
                frame_times: VecDeque::from(vec![]),

                frame_update_time: 0,
                frame_scale: 0.0,

                frame_time: 0.0,

                engine_update_time: 0.0,
                engine_render_time: 0.0,
                update_times: UpdateTimes::default(),
                render_times: RenderTimes::default(),

                physics_update_time: 0.0,

                app_update_time: 0.0,

                editor_update_time: 0.0,

                egui_update_time: 0.0,
                editor_ui_time: 0.0,
                app_ui_time: 0.0,
                egui_render_time: 0.0,

                shadow_views: 0,
                shadow_draw_calls: 0,

                particles: 0,
                particle_emitters: 0,

                gpu_shadow_time: None,
                gpu_depth_time: None,
                gpu_ssao_time: None,
                gpu_color_time: None,
                gpu_hzb_time: None,
                gpu_egui_time: None,

                frame: 0,
            },
        }
    }

    pub async fn load_texture_or_reuse_async(&mut self, path: &str, extension: Option<String>, max_tex_res: u32) -> anyhow::Result<TextureItem>
    {
        let image_bytes = load_binary_async(path).await?;

        Ok(self.load_texture_byte_or_reuse(&image_bytes, path, extension, max_tex_res))
    }

    pub fn load_texture_or_reuse(&mut self, path: &str, extension: Option<String>, max_tex_res: u32) -> anyhow::Result<TextureItem>
    {
        let image_bytes = load_binary(path)?;

        Ok(self.load_texture_byte_or_reuse(&image_bytes, path, extension, max_tex_res))
    }

    // an image file right away (blocks) - for code at runtime, the scene loader loads the textures of a scene file in the background
    pub fn load_texture_file(&mut self, path: &str) -> anyhow::Result<TextureItem>
    {
        let image_bytes = load_binary(path)?;
        let texture = Texture::new_from_file(path, &image_bytes, self.max_texture_resolution(), self.rendering.create_mipmaps);

        Ok(self.add_texture(texture))
    }

    // a loaded file with the same bytes is reused, it takes over the uuid as an alias (and the path if it had none)
    pub fn add_texture(&mut self, texture: Texture) -> TextureItem
    {
        if let Some(existing) = self.resources.textures.get(&texture.hash)
        {
            {
                let mut existing = existing.write().unwrap();
                if existing.uuid != texture.uuid && !existing.uuid_aliases.contains(&texture.uuid)
                {
                    existing.uuid_aliases.push(texture.uuid.clone());
                }

                if existing.source.is_none()
                {
                    existing.source = texture.source.clone();
                }

                existing.delete_later_request = false;
            }

            return existing.clone();
        }

        let hash = texture.hash.clone();
        let item: TextureItem = Arc::new(RwLock::new(Box::new(texture)));
        self.resources.textures.insert(hash, item.clone());

        item
    }

    pub fn load_texture_byte_or_reuse(&mut self, image_bytes: &Vec<u8>, name: &str, extension: Option<String>, max_tex_res: u32) -> TextureItem
    {
        let hash = helper::crypto::get_hash_from_byte_vec(&image_bytes);

        if self.resources.textures.contains_key(&hash)
        {
            println!("reusing texture {}", name);
            return self.resources.textures.get_mut(&hash).unwrap().clone();
        }

        let texture = Texture::new(name, &image_bytes, extension, max_tex_res);

        let arc = Arc::new(RwLock::new(Box::new(texture)));

        self.resources.textures.insert(hash, arc.clone());

        arc
    }

    // a loaded file with the same bytes is reused, it takes over the uuid as an alias (and the path if it had none)
    pub fn add_sound_source(&mut self, sound_source: SoundSource) -> SoundSourceItem
    {
        if let Some(existing) = self.resources.sound_sources.get(&sound_source.hash)
        {
            {
                let mut existing = existing.write().unwrap();
                if existing.uuid != sound_source.uuid && !existing.uuid_aliases.contains(&sound_source.uuid)
                {
                    existing.uuid_aliases.push(sound_source.uuid.clone());
                }

                if existing.source.is_none()
                {
                    existing.source = sound_source.source.clone();
                }

                // a lasting resource for the same file keeps it
                existing.temporary &= sound_source.temporary;
            }

            return existing.clone();
        }

        let hash = sound_source.hash.clone();
        let item: SoundSourceItem = Arc::new(RwLock::new(Box::new(sound_source)));
        self.resources.sound_sources.insert(hash, item.clone());

        item
    }

    // the sound resources a controller can pick from, by name
    pub fn list_sound_sources(&self) -> Vec<SoundSourceItem>
    {
        let mut sources: Vec<SoundSourceItem> = self.resources.sound_sources.values()
            .filter(|source| { let source = source.read().unwrap(); !source.delete_later_request && !source.tags.contains_starts_with(ENGINE_INTERNAL_TAG_PREFX) })
            .cloned()
            .collect();

        sources.sort_by_cached_key(|source| source.read().unwrap().name.to_lowercase());
        sources
    }

    pub fn load_sound_source_byte_or_reuse(&mut self, sound_bytes: &Vec<u8>, name: &str, extension: Option<String>) -> SoundSourceItem
    {
        let hash = helper::crypto::get_hash_from_byte_vec(&sound_bytes);

        if self.resources.sound_sources.contains_key(&hash)
        {
            println!("reusing sound source {}", name);
            let existing = self.resources.sound_sources.get_mut(&hash).unwrap().clone();
            existing.write().unwrap().temporary = false;
            return existing;
        }

        let sound_source = SoundSource::new(name, self.io.audio_device.clone(), &sound_bytes, extension);

        let arc = Arc::new(RwLock::new(Box::new(sound_source)));

        self.resources.sound_sources.insert(hash, arc.clone());

        arc
    }

    pub fn play_one_shot_sound_source(&mut self, sound_source: SoundSourceItem, volume: f32)
    {
        let mut sound = Sound::new(&sound_source.read().unwrap().name, sound_source.clone(), super::scene::components::sound::SoundType::Stereo, false);
        sound.get_data_mut().get_mut().volume = volume;
        sound.start();
        sound.update_state(None, None, true);

        self.oneshot_sounds.push(sound);
    }

    // a spatial one shot at a world position - distance_scale: up to this distance it plays at full volume
    pub fn play_one_shot_sound_source_at(&mut self, sound_source: SoundSourceItem, position: Point3<f32>, volume: f32, speed: f32, distance_scale: f32)
    {
        let mut sound = Sound::new(&sound_source.read().unwrap().name, sound_source.clone(), super::scene::components::sound::SoundType::Spatial, false);
        {
            let data = sound.get_data_mut().get_mut();
            data.volume = volume;
            data.speed = speed;
            data.spatial_distance_scale = distance_scale;
        }
        sound.set_fixed_position(Some(position));
        sound.update_state(None, None, true);
        sound.start();

        self.oneshot_sounds.push(sound);
    }

    pub fn play_one_shot_sound(&mut self, sound_path: &str, volume: f32)
    {
        let sound_path = canonical_sound_path(sound_path);

        let sound_source = self.resources.sound_sources.values()
            .find(|source| source.read().unwrap().origin_path() == Some(sound_path.as_str()))
            .cloned();

        if let Some(sound_source) = sound_source
        {
            self.play_one_shot_sound_source(sound_source, volume);
        }
        else
        {
            play_and_forget_sound(&sound_path, volume, self.main_thread_execution_queue.clone());
        }
    }

    pub fn insert_texture_or_reuse(&mut self, texture: TextureItem, name: &str) -> TextureItem
    {
        let hash = texture.read().unwrap().hash.clone();

        if self.resources.textures.contains_key(&hash)
        {
            println!("reusing texture {}", name);
            return self.resources.textures.get_mut(&hash).unwrap().clone();
        }


        self.resources.textures.insert(hash, texture.clone());

        texture
    }

    pub fn insert_mesh_resource_or_reuse(&mut self, mesh_resource: MeshResourceItem, name: &str) -> MeshResourceItem
    {
        let hash = mesh_resource.read().unwrap().hash.clone();

        if self.resources.mesh_resources.contains_key(&hash)
        {
            println!("reusing mesh resources {}", name);
            return self.resources.mesh_resources.get_mut(&hash).unwrap().clone();
        }

        self.resources.mesh_resources.insert(hash, mesh_resource.clone());

        mesh_resource
    }

    pub fn get_texture_by_id(&self, id: u32) -> Option<TextureItem>
    {
        for texture_arc in self.resources.textures.values()
        {
            let texture =  texture_arc.read().unwrap();
            if texture.id == id
            {
                return Some(texture_arc.clone());
            }
        }

        None
    }

    pub fn delete_texture_by_id(&mut self, id: u32) -> bool
    {
        for scene in &mut self.scenes
        {
            // remove texture from all materials
            for material in &mut scene.materials
            {
                let material = material.1;
                component_downcast_mut!(material, Material);
                material.remove_texture_by_id(id);
            }

            // remove texture from environment map
            if let Some(env_tex) = scene.get_data().environment_texture.as_ref()
            {
                if let Some(item) = env_tex.get()
                {
                    let same_id =
                    {
                        let texture_guard = item.read().unwrap();
                        texture_guard.id == id
                    };

                    if same_id
                    {
                        scene.get_data_mut().get_mut().environment_texture = None;
                    }
                }
            }
        }

        let len = self.resources.textures.len();
        self.resources.textures.retain(|_key, texture|
        {
            let texture = texture.read().unwrap();
            texture.id != id
        });

        self.resources.textures.len() != len
    }

    pub fn get_sound_source_by_id(&self, id: u32) -> Option<SoundSourceItem>
    {
        for sound_arc in self.resources.sound_sources.values()
        {
            let sound =  sound_arc.read().unwrap();
            if sound.id == id
            {
                return Some(sound_arc.clone());
            }
        }

        None
    }

    pub fn delete_sound_source_by_id(&mut self, id: u32) -> bool
    {
        // remove sound source from all node and instance components
        for scene in &mut self.scenes
        {
            let all_nodes = Scene::list_all_child_nodes(&scene.nodes);

            for node in all_nodes
            {
                let mut node = node.write().unwrap();

                node.components.retain(|component|
                {
                    let component = component.read().unwrap();

                    if let Some(sound) = component.as_any().downcast_ref::<Sound>()
                    {
                        if let Some(sound_source) = sound.sound_source.as_ref()
                        {
                            let sound_source = sound_source.read().unwrap();
                            if sound_source.id == id
                            {
                                return false;
                            }
                        }
                    }

                    true
                });

                for instance in node.instances.get_mut()
                {
                    let mut instance = instance.write().unwrap();

                    instance.components.retain(|component|
                    {
                        let component = component.read().unwrap();

                        if let Some(sound) = component.as_any().downcast_ref::<Sound>()
                        {
                            if let Some(sound_source) = sound.sound_source.as_ref()
                            {
                                let sound_source = sound_source.read().unwrap();
                                if sound_source.id == id
                                {
                                    return false;
                                }
                            }
                        }

                        true
                    });
                }
            }
        }

        // remove sound source
        let len = self.resources.sound_sources.len();
        self.resources.sound_sources.retain(|_key, sound|
        {
            let sound = sound.read().unwrap();
            sound.id != id
        });

        self.resources.sound_sources.len() != len
    }

    pub fn get_mesh_resource_by_id(&self, id: u32) -> Option<MeshResourceItem>
    {
        for mesh_arc in self.resources.mesh_resources.values()
        {
            let mesh =  mesh_arc.read().unwrap();
            if mesh.id == id
            {
                return Some(mesh_arc.clone());
            }
        }

        None
    }

    pub fn delete_mesh_resource_by_id(&mut self, id: u32) -> bool
    {
        // remove mesh resource from all node components
        for scene in &mut self.scenes
        {
            let all_nodes = Scene::list_all_child_nodes(&scene.nodes);

            for node in all_nodes
            {
                let mut node = node.write().unwrap();

                node.components.retain(|component|
                {
                    let component = component.read().unwrap();

                    if let Some(mesh) = component.as_any().downcast_ref::<Mesh>()
                    {
                        if let Some(mesh_resource) = mesh.mesh_resource.as_ref()
                        {
                            let mesh_resource = mesh_resource.read().unwrap();
                            if mesh_resource.id == id
                            {
                                return false;
                            }
                        }
                    }

                    true
                });
            }
        }

        // remove mesh resource
        let len = self.resources.mesh_resources.len();
        self.resources.mesh_resources.retain(|_key, mesh|
        {
            let mesh = mesh.read().unwrap();
            mesh.id != id
        });

        self.resources.mesh_resources.len() != len
    }

    pub fn load_scene_env_map(&mut self, path: &str, scene_id: u32)
    {
        let path = path.to_string().clone();

        //load default env texture
        let main_queue = self.main_thread_execution_queue.clone();
        let max_res = self.max_texture_resolution();
        spawn_thread(move ||
        {
            load_texture(path.as_str(), main_queue.clone(), Some(TextureType::Environment), Some(scene_id), None, true, max_res);
        });
    }

    pub fn add_scene(&mut self, name: &str) -> &mut SceneItem
    {
        let scenes_amount = self.scenes.len();

        let mut scene = crate::state::scene::scene::Scene::new(name);

        if scenes_amount == 0
        {
            scene.active = true;
        }

        scene.add_defaults();
        self.scenes.push(Box::new(scene));

        self.scenes.last_mut().unwrap()
    }

    pub fn get_active_scene(&self) -> Option<&SceneItem>
    {
        for scene in &self.scenes
        {
            if scene.active
            {
                return Some(&scene);
            }
        }

        None
    }

    pub fn get_active_scene_mut(&mut self) -> Option<&mut SceneItem>
    {
        for scene in &mut self.scenes
        {
            if scene.active
            {
                return Some(scene);
            }
        }

        None
    }

    pub fn get_active_scene_id(&self) -> Option<u32>
    {
        let scene = self.get_active_scene();
        if let Some(scene) = scene
        {
            return Some(scene.id);
        }
        None
    }

    pub fn set_active_scene(&mut self, id: u32)
    {
        let run_mode = self.run_mode;
        let mut changed = vec![];

        for (index, scene) in self.scenes.iter_mut().enumerate()
        {
            let active = scene.id == id;
            if scene.active != active
            {
                scene.active = active;
                changed.push(index);
            }
        }

        // leaving a scene stops it like the stop button, entering starts it fresh
        self.sync_physics_run_state();

        for index in changed
        {
            let scene = &mut self.scenes[index];
            if scene.active && !scene.is_loaded()
            {
                // it starts once its content is there - see finish_scene_loading
                let scene_id = scene.id;
                if !self.activated_while_loading.contains(&scene_id)
                {
                    self.activated_while_loading.push(scene_id);
                }
                self.load_scene(scene_id);
            }
            else if scene.active
            {
                scene.notify_run_mode_changed(RunMode::Edit, run_mode);
            }
            else
            {
                scene.notify_run_mode_changed(run_mode, RunMode::Edit);
            }
        }
    }

    pub fn find_scene_by_id(&self, id: u32) -> Option<&SceneItem>
    {
        for scene in &self.scenes
        {
            if scene.id == id
            {
                return Some(&scene);
            }
        }

        None
    }

    pub fn find_scene_by_id_mut(&mut self, id: u32) -> Option<&mut SceneItem>
    {
        for scene in &mut self.scenes
        {
            if scene.id == id
            {
                return Some(scene);
            }
        }

        None
    }

    pub fn delete_scene_by_id(&mut self, id: u32, clear_resouces: bool) -> bool
    {
        let mut was_active = false;
        {
            for scene in &mut self.scenes
            {
                if scene.id == id
                {
                    if clear_resouces
                    {
                        scene.clear(true, true);
                    }

                    if scene.active
                    {
                        was_active = true;
                    }
                }
            }
        }

        let len = self.scenes.len();
        self.scenes.retain(|scene| scene.id != id);
        let success = self.scenes.len() != len;

        // mark another scene as active if the deleted one was active
        if was_active && self.scenes.len() > 0 && self.get_active_scene().is_none()
        {
            self.scenes[0].active = true;

            let first_id = self.scenes[0].id;
            if self.scenes[0].load_state == SceneLoadState::Unloaded
            {
                self.load_scene(first_id);
            }
        }

        success
    }

    pub fn is_scene_loading(&self, id: u32) -> bool
    {
        self.find_scene_by_id(id).is_some_and(|scene| scene.load_state == SceneLoadState::Loading)
    }

    pub fn is_scene_loaded(&self, id: u32) -> bool
    {
        self.find_scene_by_id(id).is_some_and(|scene| scene.is_loaded())
    }

    // loads the content of a scene of the project in the background - App::scene_loaded tells when it is there
    pub fn load_scene(&mut self, id: u32) -> bool
    {
        crate::state::project::loader::load_scene_content(self, id)
    }

    // removes the content of a scene, the scene itself stays (load_scene brings it back from its file)
    // textures and meshes no other scene uses are freed - sound sources are shared resources and stay
    pub fn unload_scene(&mut self, id: u32) -> bool
    {
        let Some(scene) = self.find_scene_by_id_mut(id) else { return false; };

        match scene.load_state
        {
            SceneLoadState::Unloaded => return true,
            SceneLoadState::Loading =>
            {
                console_warning!("scene '{}' is still loading - it can not be unloaded yet", scene.name);
                return false;
            },
            SceneLoadState::Loaded => {},
        }

        if scene.active
        {
            console_warning!("scene '{}' is active - activate another one before unloading it", scene.name);
            return false;
        }

        if scene.source.is_none()
        {
            console_warning!("scene '{}' has no file to load it from again - save the project first", scene.name);
            return false;
        }

        let name = scene.name.clone();
        let content = scene.unload_content();

        let mut freed_textures = 0;
        let used_textures: std::collections::HashSet<u32> = self.scenes.iter().flat_map(|scene| scene.used_texture_ids()).collect();
        for texture in content.textures
        {
            if !used_textures.contains(&texture.read().unwrap().id)
            {
                texture.write().unwrap().delete_later();
                freed_textures += 1;
            }
        }

        // the content is gone: only the list of the resources (and this loop) still hold the mesh
        let mut freed_meshes = 0;
        for mesh_resource in content.mesh_resources
        {
            if Arc::strong_count(&mesh_resource) <= 2
            {
                mesh_resource.write().unwrap().delete_later();
                freed_meshes += 1;
            }
        }

        self.activated_while_loading.retain(|scene_id| *scene_id != id);
        self.loaded_scenes.retain(|scene_id| *scene_id != id);
        self.unloaded_scenes.push(id);

        console_log!("scene '{}' unloaded: {} textures, {} meshes freed", name, freed_textures, freed_meshes);
        true
    }

    pub fn finish_scene_loading(&mut self, id: u32)
    {
        let run_mode = self.run_mode;
        let start = self.activated_while_loading.contains(&id);
        self.activated_while_loading.retain(|scene_id| *scene_id != id);

        let Some(scene) = self.find_scene_by_id_mut(id) else { return; };
        scene.load_state = SceneLoadState::Loaded;

        if scene.active && start
        {
            scene.notify_run_mode_changed(RunMode::Edit, run_mode);
        }

        self.unloaded_scenes.retain(|scene_id| *scene_id != id);
        if !self.loaded_scenes.contains(&id)
        {
            self.loaded_scenes.push(id);
        }
    }

    pub fn delete_all_scenes(&mut self, clear_resouces: bool) -> bool
    {
        if clear_resouces
        {
            for scene in &mut self.scenes
            {
                scene.clear(true, true);
            }

            // the scene files bring their sounds - kept ones would end up in the next project's files
            self.resources.sound_sources.retain(|_key, sound_source| sound_source.read().unwrap().tags.contains_starts_with(ENGINE_INTERNAL_TAG_PREFX));
        }

        let len = self.scenes.len();
        self.scenes.clear();
        self.activated_while_loading.clear();

        len > 0 && self.scenes.is_empty()
    }

    pub fn max_texture_resolution(&self) -> u32
    {
        if let Some(max_tex_resolution) = self.rendering.max_texture_resolution
        {
            return max_tex_resolution;
        }

        self.rendering_adapter.max_texture_resolution
    }

    // Switching the mode always starts unpaused - resuming a run that was left while
    // frozen would otherwise look like nothing happened at all.
    pub fn set_run_mode(&mut self, run_mode: RunMode)
    {
        if self.run_mode == run_mode
        {
            return;
        }

        let old_run_mode = self.run_mode;

        self.run_mode = run_mode;
        self.pause = false;
        self.game_pause = false;

        self.sync_physics_run_state();

        for scene in &mut self.scenes
        {
            scene.notify_run_mode_changed(old_run_mode, run_mode);
        }
    }

    // The mode that actually drives this frame. Pausing does not change the selected
    // mode, it only drops the update down to edit level, so the physics snapshot stays
    // untouched and resuming continues exactly where it stopped.
    pub fn effective_run_mode(&self) -> RunMode
    {
        if self.paused()
        {
            self.run_mode.min(RunMode::Edit)
        }
        else
        {
            self.run_mode
        }
    }

    // the mode the picture, the cameras and the editor follow: a pause of the game keeps the game view
    pub fn view_run_mode(&self) -> RunMode
    {
        if self.pause
        {
            self.run_mode.min(RunMode::Edit)
        }
        else
        {
            self.run_mode
        }
    }

    // frozen by the editor or by the game
    pub fn paused(&self) -> bool
    {
        self.pause || self.game_pause
    }

    pub fn sync_physics_run_state(&mut self)
    {
        let running = self.run_mode.runs_physics();

        for scene in &mut self.scenes
        {
            scene.physics.set_running(running && scene.active);
        }
    }

    // the msaa count the adapter supports - a project or the game may ask for more (saved video settings, another gpu)
    pub fn msaa_samples(&self) -> u32
    {
        (*self.rendering.msaa.get_ref()).min(self.rendering_adapter.max_msaa_samples.max(1))
    }

    pub fn update(&mut self, time: u128, time_delta: f32, frame: u64) -> f32
    {
        // scenes can be loaded or switched at any time, so this is re-applied every frame
        self.sync_physics_run_state();

        let run_mode = self.effective_run_mode();

        let mut physics_update_time = 0.0;

        // ********** update scenes **********
        for scene in &mut self.scenes
        {
            if !scene.active
            {
                continue;
            }

            physics_update_time += scene.update(&mut self.io, time, time_delta, frame, run_mode, &mut self.stats.update_times);
        }

        // ********** textures **********
        // check for delete later textures
        // see: delete_node_by_id
        self.resources.textures.retain(|_key, texture|
        {
            if texture.read().unwrap().delete_later_request
            {
                return false;
            }
            true
        });

        // ********** mesh resources **********
        // check for delete later mesh resources
        // see: delete_node_by_id
        self.resources.mesh_resources.retain(|_key, mesh_resource|
        {
            if mesh_resource.read().unwrap().delete_later_request
            {
                return false;
            }
            true
        });

        // update hash
        let mut mesh_resource_key_updates = vec![];
        for (key, mesh_resource) in &self.resources.mesh_resources
        {
            let new_hash = mesh_resource.read().unwrap().hash.clone();
            if key != &new_hash
            {
                mesh_resource_key_updates.push(key.clone());
            }
        }

        for old_mesh_resource_key in mesh_resource_key_updates
        {
            if let Some(value) = self.resources.mesh_resources.remove(&old_mesh_resource_key)
            {
                let new_hash = value.read().unwrap().hash.clone();
                self.resources.mesh_resources.insert(new_hash, value);
            }
        }

        // ********** sound sources **********
        // check for delete later sound sources
        // see: delete_node_by_id
        self.resources.sound_sources.retain(|_key, sound_source|
        {
            if sound_source.read().unwrap().delete_later_request
            {
                return false;
            }
            true
        });

        // ********** fire-and-forget sounds **********
        let mut finished_sound_sources: HashMap<u32, SoundSourceItem> = HashMap::new();
        // the spatial ones follow the listener
        for sound in self.oneshot_sounds.iter_mut()
        {
            sound.update_state(None, None, false);
        }
        self.oneshot_sounds.retain(|sound|
        {
            if sound.stopped()
            {
                if let Some(sound_source) = sound.sound_source.as_ref()
                {
                    finished_sound_sources.insert(sound_source.read().unwrap().id, sound_source.clone());
                }
                return false;
            }
            true
        });

        for (_, sound_source) in finished_sound_sources
        {
            if Arc::strong_count(&sound_source) == 2 && sound_source.read().unwrap().temporary
            {
                sound_source.write().unwrap().delete_later();
            }
        }

        physics_update_time
    }

    pub fn clear(&mut self)
    {
        self.resources.textures.clear();
        self.oneshot_sounds.clear();
    }

    pub fn print(&self)
    {
        println!("");
        println!("ADAPTER:");
        println!(" - adapter: {}", self.rendering_adapter.name);
        println!(" - driver: {}", self.rendering_adapter.driver);
        println!(" - driver info: {}", self.rendering_adapter.driver_info);
        println!(" - backend: {}", self.rendering_adapter.backend);
        println!(" - storage_buffer_array_support: {}", self.rendering_adapter.storage_buffer_array_support);
        println!(" - occlusion_culling_support: {}", self.rendering_adapter.occlusion_culling_support);
        println!(" - ssao_support: {}", self.rendering_adapter.ssao_support);
        println!(" - max msaa_samples: {}", self.rendering_adapter.max_msaa_samples);

        println!("");

        println!("SCENES:");

        // print scenes
        for scene in &self.scenes
        {
            scene.print();
        }
    }
}
#[cfg(test)]
mod tests
{
    use super::RunMode;

    #[test]
    fn the_modes_are_ordered_by_how_much_runs()
    {
        assert!(RunMode::Stopped < RunMode::Edit);
        assert!(RunMode::Edit < RunMode::Simulate);
        assert!(RunMode::Simulate < RunMode::Play);
    }

    #[test]
    fn only_a_stopped_engine_skips_the_update()
    {
        assert!(!RunMode::Stopped.updates_engine());
        assert!(RunMode::Edit.updates_engine());
        assert!(RunMode::Simulate.updates_engine());
        assert!(RunMode::Play.updates_engine());
    }

    #[test]
    fn physics_starts_at_simulate_and_game_logic_only_at_play()
    {
        assert!(!RunMode::Stopped.runs_physics());
        assert!(!RunMode::Edit.runs_physics());
        assert!(RunMode::Simulate.runs_physics());
        assert!(RunMode::Play.runs_physics());

        assert!(!RunMode::Simulate.runs_game_logic());
        assert!(RunMode::Play.runs_game_logic());
    }

    #[test]
    fn pausing_drops_a_running_mode_to_edit_level()
    {
        // this is what effective_run_mode does, without needing a whole State
        assert_eq!(RunMode::Play.min(RunMode::Edit), RunMode::Edit);
        assert_eq!(RunMode::Simulate.min(RunMode::Edit), RunMode::Edit);

        // and a stopped engine stays stopped
        assert_eq!(RunMode::Stopped.min(RunMode::Edit), RunMode::Stopped);
    }
}
