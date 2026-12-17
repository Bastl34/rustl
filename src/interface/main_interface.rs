#![allow(dead_code)]

use std::cell::RefCell;
use std::env;
use std::mem::swap;
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use web_time::{Instant, SystemTime, UNIX_EPOCH};
use std::vec;

use gilrs::Gilrs;
use nalgebra::{Vector2, Point2};
use winit::dpi::PhysicalPosition;
use winit::event::ElementState;
use winit::keyboard::ModifiersKeyState;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, Fullscreen, CursorGrabMode, Icon, WindowId, CustomCursor, CursorIcon};

use crate::helper::concurrency::execution_queue::ExecutionQueue;
use crate::helper::platform::is_mac;
use crate::input::input_point::PointState;
use crate::input::keyboard::{Key, Modifier};
#[cfg(not(feature = "editor"))]
use crate::state::state::MouseCapture;
use crate::interface::winit::winit_map_mouse_button;
use crate::output::audio_device::AudioDevice;
#[cfg(not(target_arch = "wasm32"))]
use crate::state::resources::utilities::resource_utils::play_and_forget_sound;
use crate::state::scene::utilities::scene_utils::highlight_and_unhighlight_scene_meshes;
use crate::{console_debug, console_error, console_log, rendering};
use crate::rendering::post_process::PostTarget;
use crate::state::scene::post_effect::PostEffect;
use crate::rendering::egui::EGui;
use crate::rendering::scene::Scene;
use crate::rendering::wgpu::WGpu;
use crate::state::helper::render_item::get_render_item_mut;
use crate::state::project::loader::load_and_apply_project;
use crate::state::scene::scene::SceneLoadState;
use crate::state::state::{RenderTimes, State, UpdateTimes, FPS_CHART_VALUES, REFERENCE_UPDATE_FRAMES, take_elapsed_ms};

use super::app::{App, project_app_factory};
use super::context::Context;
use super::gilrs::{gilrs_event, gilrs_initialize};
use super::winit::{winit_map_key, winit_map_physical_key};

#[cfg(feature = "editor")]
use crate::gui::editor::editor::Editor;

// the project of a build, packed by scripts/build.mjs
const APP_PROJECT: &str = "project/app.project";

// the time of an update while there is no frame to draw into (the window hidden, the display off)
#[cfg(not(target_arch = "wasm32"))]
const HIDDEN_FRAME: std::time::Duration = std::time::Duration::from_micros(16_667);

pub struct MainInterface
{
    pub context: Context,

    // the code of the project - created when Play starts, dropped when it ends
    project_app: Option<Box<dyn App>>,
    project_app_started: bool,

    // an app drew its ui into the main window this frame (play mode / exports)
    app_ui: bool,

    // the scenes render into it while a camera has post effects
    post_target: PostTarget,

    // the end of the last update without a frame to draw into (the window hidden, the display off)
    #[cfg(not(target_arch = "wasm32"))]
    hidden_frame_at: Instant,

    gilrs: Option<Gilrs>,

    // the gamepad rumbles still playing (dropped when their time is up)
    #[cfg(not(target_arch = "wasm32"))]
    rumbles: Vec<(gilrs::ff::Effect, std::time::Instant)>,

    // the game releases the mouse on Esc or focus loss, a click captures it again
    #[cfg(not(feature = "editor"))]
    mouse_released: bool,
    // the game wanted the mouse last frame: wanting it again (its menu closed) takes it back
    #[cfg(not(feature = "editor"))]
    capture_was_wanted: bool,

    // a click right after the window got the focus only focuses it - the game does not get it
    focus_click_until: Option<Instant>,

    // the cursor is hidden and grabbed - only while the window has the focus
    mouse_captured: bool,
    // a visible cursor held inside a fullscreen game window (its menus) - it does not wander onto another monitor
    mouse_confined: bool,
    // the grab holds the cursor in place (wayland, macos) - no centering
    mouse_locked: bool,
    // windows: a transparent cursor image while captured - winit's ShowCursor hiding can stay stuck on visible (cursor in the middle)
    blank_cursor: Option<CustomCursor>,

    // the browser releases the pointer lock on Esc itself
    #[cfg(all(not(feature = "editor"), target_arch = "wasm32"))]
    pointer_lock_seen: bool,

    // browsers only allow fullscreen after a user gesture - retried once on the first click/key/touch
    #[cfg(target_arch = "wasm32")]
    fullscreen_needs_gesture: bool,

    #[cfg(feature = "editor")]
    editor_gui: Option<Editor>,
}

impl MainInterface
{
    //pub async fn new(window: Arc<Window>, event_loop: &winit::event_loop::EventLoop<()>) -> Self
    pub async fn new(window: Arc<Window>) -> Self
    {
        let audio_device = AudioDevice::default();
        let state = State::new(Arc::new(RwLock::new(Box::new(audio_device))));
        let state = Rc::new(RefCell::new(state));

        let samlpes;
        let mut wgpu: WGpu;
        {
            let state = &mut *(state.borrow_mut());
            state.width = window.inner_size().width.max(1);
            state.height = window.inner_size().height.max(1);
            state.scale_factor = window.scale_factor() as f32;

            wgpu = WGpu::new(window.clone(), state).await;

            state.rendering.msaa.set(state.msaa_samples());
            samlpes = state.msaa_samples();
            console_log!("msaa: {}x (adapter max {}x)", samlpes, state.rendering_adapter.max_msaa_samples);

            wgpu.create_msaa_texture(samlpes);
        }

        let egui = EGui::new(&wgpu, window.clone());

        #[cfg(feature = "editor")]
        let editor_gui =
        {
            let use_editor = !env::args().any(|a| a == "--no-editor");
            if use_editor { Some(Editor::new()) } else { None }
        };

        let gilrs_res = Gilrs::new();
        let mut gilrs = None;
        if let Ok(gilrs_res) = gilrs_res
        {
            gilrs = Some(gilrs_res);
        }

        let mut interface = Self
        {
            context: Context
            {
                state,

                window_title: format!("Rustl v{}", env!("CARGO_PKG_VERSION")),
                window_minimized: false,

                wgpu,
                window,
                egui,

                on_before_render: crate::helper::observable::Observable::new(),
                on_after_render: crate::helper::observable::Observable::new(),
                on_resize: crate::helper::observable::Observable::new(),
                on_exit: crate::helper::observable::Observable::new(),
            },

            project_app: None,
            project_app_started: false,
            app_ui: false,

            post_target: PostTarget::new(),
            #[cfg(not(target_arch = "wasm32"))]
            hidden_frame_at: Instant::now(),

            gilrs,

            #[cfg(not(target_arch = "wasm32"))]
            rumbles: vec![],

            // the browser only grants the pointer lock on a click
            #[cfg(not(feature = "editor"))]
            mouse_released: cfg!(target_arch = "wasm32"),
            #[cfg(not(feature = "editor"))]
            capture_was_wanted: false,

            focus_click_until: None,

            mouse_captured: false,
            mouse_confined: false,
            mouse_locked: false,
            blank_cursor: None,

            #[cfg(all(not(feature = "editor"), target_arch = "wasm32"))]
            pointer_lock_seen: false,

            #[cfg(target_arch = "wasm32")]
            fullscreen_needs_gesture: false,

            #[cfg(feature = "editor")]
            editor_gui,
        };

        let main_scene_id = interface.scene_init();
        interface.init(main_scene_id);

        interface
    }

    pub fn init(&mut self, scene_id: u32)
    {
        super::winit::read_layout_labels();
        {
            let state = &mut *(self.context.state.borrow_mut());

            // gamepad init
            if let Some(gilrs) = &mut self.gilrs
            {
                gilrs_initialize(state, gilrs);
            }

            // init editor
            #[cfg(feature = "editor")]
            if let Some(editor_gui) = &mut self.editor_gui
            {
                editor_gui.init(state, &self.context.egui, scene_id);
            }
        }

        {
            let state = &mut *(self.context.state.borrow_mut());
            Self::load_startup_project(state);
        }
    }

    // native: the .project command line arg, else the project packed by scripts/build.mjs
    pub fn startup_project() -> Option<String>
    {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(project) = env::args().find(|a| a.ends_with(".project"))
        {
            return Some(project);
        }

        crate::resources::resources::exists(APP_PROJECT).then(|| APP_PROJECT.to_string())
    }

    fn load_startup_project(state: &mut State)
    {
        let Some(project) = Self::startup_project() else { return; };

        load_and_apply_project(state, project.as_str(), Some(Box::new(|state|
        {
            let scene_id = state.get_active_scene_id();
            if let Some(scene_id) = scene_id
            {
                state.load_scene_env_map("textures/environment/footprint_court.jpg", scene_id);
            }

            // projects saved with cameras and lights bring their own - the not loaded ones get theirs when they are loaded
            for scene in &mut state.scenes
            {
                if scene.load_state != SceneLoadState::Unloaded && scene.cameras.is_empty()
                {
                    scene.add_default_lights_and_cam();
                }
            }
        })));
    }

    pub fn window(&self) -> &Window
    {
        &self.context.window
    }

    // Some(reason): the gpu device is gone - the window loop exits
    pub fn device_lost(&self) -> Option<String>
    {
        self.context.wgpu.lost()
    }

    pub fn resize(&mut self, dimensions: Option<winit::dpi::PhysicalSize<u32>>, scale_factor: Option<f64>)
    {
        if self.device_lost().is_some()
        {
            return;
        }

        let mut width;
        let mut height;

        if let Some(dimensions) = dimensions
        {
            width = dimensions.width;
            height = dimensions.height;
        }
        else
        {
            let size = self.context.window.inner_size();
            width = size.width;
            height = size.height;
        }

        self.context.window_minimized = width == 0 && height == 0;

        console_log!("resize {}x{} (minimized: {})", width, height, self.context.window_minimized);

        if width == 0 { width = 1; }
        if height == 0 { height = 1; }

        self.context.wgpu.resize(width, height);
        self.context.egui.resize(width, height, scale_factor);

        crate::notify_observable!(&mut self.context, on_resize);

        {
            let state = &mut *(self.context.state.borrow_mut());

            state.width = width;
            state.height = height;
            state.scale_factor = self.context.window.scale_factor() as f32;

            for scene in &mut state.scenes
            {
                scene.update_resolution(width, height);

                let mut render_item = scene.render_item.take();

                // not rendered yet (resize before the first frame) - it gets created with the current size
                if let Some(render_item) = render_item.as_mut()
                {
                    let render_scene = get_render_item_mut::<Scene>(render_item);
                    render_scene.resize(&mut self.context.wgpu, scene, width, height);
                }

                scene.render_item = render_item;
            }

            // reset input states
            state.io.input_manager.reset();
        }

        if let Some(app) = &mut self.project_app
        {
            app.resize(&mut self.context);
        }
    }

    pub fn scene_init(&mut self) -> u32
    {
        //init scene
        let state = &mut *(self.context.state.borrow_mut());

        let scene_id = state.add_scene("main scene").id;
        state.set_active_scene(scene_id);

        scene_id
    }

    pub fn app_update(&mut self)
    {
        if let Some(app) = &mut self.project_app
        {
            app.update(&mut self.context);
        }
    }

    pub fn update(&mut self)
    {
        if self.context.window_minimized && !self.project_app.as_ref().map_or(false, |a| a.allow_window_minimized_updates())
        {
            return;
        }

        if self.device_lost().is_some()
        {
            return;
        }

        let frame_time = Instant::now();

        // ******************** key bindings ********************
        {
            // screenshot - not on the web: the gpu readback is async there and there is no file system to save it to
            #[cfg(not(target_arch = "wasm32"))]
            let state = &mut *(self.context.state.borrow_mut());
            #[cfg(not(target_arch = "wasm32"))]
            if state.io.input_manager.keyboard.is_pressed_no_wait(Key::F12)
            {
                play_and_forget_sound("sounds/screenshot.ogg", 1.0, state.main_thread_execution_queue.clone());
                state.debug.save_screenshot = true;
            }
        }

        // ******************** update game controller ********************
        {
            let state = &mut *(self.context.state.borrow_mut());
            if let Some(gilrs) = &mut self.gilrs
            {
                gilrs_event(state, gilrs, state.stats.frame);

                #[cfg(not(target_arch = "wasm32"))]
                super::gilrs::gilrs_rumble(state, gilrs, &mut self.rumbles);
            }

            for gamepad in state.io.input_manager.gamepads.values_mut()
            {
                gamepad.rumble = None;
            }
        }


        // ******************** update stats ********************
        {
            let state = &mut *(self.context.state.borrow_mut());

            // builds without the editor: the title is the project and its version ("Rustl-Volt v0.1.0") as soon as it is loaded
            #[cfg(not(feature = "editor"))]
            {
                let name = state.project.name.trim();
                let game_title = match state.project.version.trim() { "" => name.to_string(), version => format!("{name} v{version}") };
                if !name.is_empty() && self.context.window.title() != game_title { self.context.window.set_title(&game_title); }
            }

            // fps
            let current_time = state.stats.fps_timer.elapsed().as_millis();
            state.stats.fps += 1;

            if current_time / 1000 > state.stats.last_time / 1000 && state.stats.frame_times.len() > 0
            {
                state.stats.last_time = state.stats.fps_timer.elapsed().as_millis();

                // average fps
                state.stats.last_fps = state.stats.fps;
                state.stats.fps_average_chart.push_back(state.stats.last_fps);

                // 1% low fps
                let mut sorted_times: Vec<f32> = state.stats.frame_times.iter().map(|x| *x).collect();
                sorted_times.sort_by(|a, b| b.partial_cmp(a).unwrap());

                let one_percent_index = (sorted_times.len() as f32 * 0.01).ceil() as usize;
                let one_percent_slowest_time = sorted_times.get(one_percent_index.saturating_sub(1)).copied().unwrap_or(*sorted_times.last().unwrap());

                state.stats.last_fps_1_percent_low = (1_000_000.0 / one_percent_slowest_time) as u32;
                state.stats.fps_1_percent_low_chart.push_back(state.stats.last_fps_1_percent_low);

                if state.stats.fps_average_chart.len() > FPS_CHART_VALUES
                {
                    state.stats.fps_average_chart.pop_front();
                    state.stats.fps_1_percent_low_chart.pop_front();
                }

                #[cfg(any(feature = "editor", target_arch = "wasm32"))]
                let title = if state.project.name.trim().is_empty()
                {
                    self.context.window_title.clone()
                }
                else if state.project.version.trim().is_empty()
                {
                    format!("{} | {}", &self.context.window_title, state.project.name.trim())
                }
                else
                {
                    format!("{} | {} v{}", &self.context.window_title, state.project.name.trim(), state.project.version.trim())
                };

                // builds without the editor set only the project and its version (top of the stats, every frame)
                #[cfg(feature = "editor")]
                self.context.window.set_title(format!("{} | FPS: {} (1%L: {})", title, state.stats.last_fps, state.stats.last_fps_1_percent_low).as_str());

                // winit only sets the canvas alt text on web - the tab title gets the project without fps
                #[cfg(target_arch = "wasm32")]
                if let Some(document) = web_sys::window().and_then(|window| window.document())
                {
                    document.set_title(&title);
                }

                state.stats.fps = 0;
                state.stats.frame_times.clear();
            }

            // frame scale
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros();

            if state.stats.frame_update_time > 0 && now > state.stats.frame_update_time
            {
                state.stats.frame_scale = REFERENCE_UPDATE_FRAMES / (1000000.0 / (now - state.stats.frame_update_time) as f32);
            }

            state.stats.frame_update_time = now;
        }


        // ******************** editor/ui update ********************
        #[cfg(feature = "editor")]
        if let Some(editor_gui) = &mut self.editor_gui
        {
            let now = Instant::now();
            let state = &mut *(self.context.state.borrow_mut());
            editor_gui.update(state, &mut self.context.wgpu, &self.context.egui.ctx);

            state.stats.editor_update_time = now.elapsed().as_micros() as f32 / 1000.0;
        }


        // ******************** create render items if needed ********************
        {
            let state = &mut *(self.context.state.borrow_mut());
            let samlpes = state.msaa_samples();

            // move out scenes from state to prevent using multiple mut borrows
            let mut scenes = vec![];
            swap(&mut state.scenes, &mut scenes);

            for scene in &mut scenes
            {
                // a scene without its content gets no gpu resources
                if scene.render_item.is_some() || scene.load_state == SceneLoadState::Unloaded
                {
                    continue;
                }

                let render_item = Scene::new(&mut self.context.wgpu, state, scene, samlpes);
                scene.render_item = Some(Box::new(render_item));
            }

            swap(&mut scenes, &mut state.scenes);
        }


        // ******************** update rendering states ********************
        {
            let state = &mut *(self.context.state.borrow_mut());

            // present mode
            let (present_mode, present_mode_changed) = state.rendering.present_mode.consume_clone();
            if present_mode_changed
            {
                self.context.wgpu.set_present_mode(present_mode);
            }

            // frames in flight
            let (low_latency, low_latency_changed) = state.rendering.low_latency.consume_clone();
            if low_latency_changed
            {
                self.context.wgpu.set_low_latency(low_latency);
            }

            // full screen
            let (fullscreen, fullscreen_changed) = state.rendering.fullscreen.consume_clone();
            if fullscreen_changed
            {
                let mut fullscreen_mode = None;
                if fullscreen { fullscreen_mode = Some(Fullscreen::Borderless(None)); }
                self.context.window.set_fullscreen(fullscreen_mode);

                #[cfg(target_arch = "wasm32")]
                { self.fullscreen_needs_gesture = fullscreen && self.context.window.fullscreen().is_none(); }
            }

            #[cfg(target_arch = "wasm32")]
            if self.fullscreen_needs_gesture
            {
                let input = &state.io.input_manager;
                if input.mouse.is_any_button_holding() || input.keyboard.is_any_key_holding() || input.touch.has_touches()
                {
                    self.fullscreen_needs_gesture = false;
                    if *state.rendering.fullscreen.get_ref()
                    {
                        self.context.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                    }
                }
            }
        }

        // ******************** build ui ********************
        // without the editor ui the apps draw after the engine update: overlays projected with the camera match the rendered frame
        let editor_ui = self.editor_visible();
        if editor_ui
        {
            self.build_ui();
        }


        // ******************** app update ********************
        self.notify_scenes_loaded();
        self.update_project_app();

        if self.context.state.borrow().run_mode.updates_engine()
        {
            let now = Instant::now();
            self.app_update();

            let state = &mut *(self.context.state.borrow_mut());
            state.stats.app_update_time = now.elapsed().as_micros() as f32 / 1000.0;
        }


        // ******************** update main thread queue ********************
        {
            let state = &mut *(self.context.state.borrow_mut());
            let main_queue = state.main_thread_execution_queue.clone();
            ExecutionQueue::run_all(main_queue, state);
        }


        // ******************** update scene and rendering items ********************
        if self.context.state.borrow().run_mode.updates_engine()
        {
            let engine_update_time = Instant::now();

            let (msaa_changed, msaa_samples) =
            {
                let state = &mut *(self.context.state.borrow_mut());

                // msaa - clamped to what the adapter supports: the game sets its own count (8x by default)
                let (_, msaa_changed) = state.rendering.msaa.consume_clone();
                let msaa_samples = state.msaa_samples();

                if msaa_changed
                {
                    self.context.wgpu.create_msaa_texture(msaa_samples);
                }

                state.stats.update_times = UpdateTimes::default();
                let physics_update_time = state.update(state.stats.frame_update_time, state.stats.frame_scale, state.stats.frame);
                state.stats.physics_update_time = physics_update_time / 1000.0; // physic times are based on micros

                (msaa_changed, msaa_samples)
            };

            // the app after the scene update: its scene changes still get their render items below
            let app_post_update_time = Instant::now();
            if let Some(app) = &mut self.project_app
            {
                app.post_update(&mut self.context);
            }
            let app_post_update_time = app_post_update_time.elapsed().as_micros() as f32 / 1000.0;

            // lost during this frame: the render items would create gpu objects on the dead device
            if self.device_lost().is_some()
            {
                return;
            }

            let state = &mut *(self.context.state.borrow_mut());
            state.stats.app_update_time += app_post_update_time;

            let render_state_time = Instant::now();
            rendering::state::update(&mut self.context.wgpu, state);
            state.stats.update_times.render_state = render_state_time.elapsed().as_secs_f32() * 1000.0;

            // move out scenes from state to prevent using multiple mut borrows
            let mut scenes = vec![];
            swap(&mut state.scenes, &mut scenes);

            for scene in &mut scenes
            {
                if !scene.active
                {
                    continue;
                }

                if scene.render_item.is_none()
                {
                    continue;
                }

                let mut render_item = scene.render_item.take();

                let render_scene = get_render_item_mut::<Scene>(render_item.as_mut().unwrap());

                if msaa_changed
                {
                    render_scene.msaa_sample_size_update(&mut self.context.wgpu, scene, msaa_samples);
                }

                if state.rendering.debug.wireframe_mode != render_scene.wireframe_mode
                {
                    render_scene.wireframe_mode_update(&mut self.context.wgpu, scene, state.rendering.debug.wireframe_mode);
                }

                if state.rendering.reverse_z != render_scene.reverse_z
                {
                    render_scene.reverse_z_update(&mut self.context.wgpu, scene, state.rendering.reverse_z);
                }

                if state.rendering.debug.xray_mode != render_scene.xray_mode || (state.rendering.debug.xray_mode && state.rendering.debug.xray_alpha != render_scene.xray_alpha)
                {
                    render_scene.xray_mode_update(&mut self.context.wgpu, scene, state.rendering.debug.xray_mode, state.rendering.debug.xray_alpha);
                }

                render_scene.update(&mut self.context.wgpu, state, scene);

                scene.render_item = render_item;
            }

            swap(&mut scenes, &mut state.scenes);

            state.stats.engine_update_time = engine_update_time.elapsed().as_micros() as f32 / 1000.0;
            state.stats.engine_update_time -= state.stats.physics_update_time + app_post_update_time; // get raw update time without physics and the app
        }

        if !editor_ui
        {
            self.build_ui();
        }


        // ******************** render ********************
        if self.device_lost().is_some()
        {
            return;
        }

        crate::notify_observable!(&mut self.context, on_before_render);

        if let Some((output, view, msaa_view)) = self.context.wgpu.start_render()
        {
            let mut engine_encoder = self.context.wgpu.create_command_encoder();
            let mut egui_encoder = self.context.wgpu.create_command_encoder();
            {
                let state = &mut *(self.context.state.borrow_mut());

                // render scenes
                {
                    let engine_render_time = Instant::now();

                    state.stats.render_times = RenderTimes::default();
                    state.stats.draw_calls = 0;
                    state.stats.occlusion_culled_objects = 0;
                    state.stats.frustum_culled_objects = 0;
                    state.stats.shadow_views = 0;
                    state.stats.shadow_draw_calls = 0;
                    state.stats.particles = 0;
                    state.stats.particle_emitters = 0;

                    state.stats.gpu_shadow_time = None;
                    state.stats.gpu_depth_time = None;
                    state.stats.gpu_ssao_time = None;
                    state.stats.gpu_color_time = None;
                    state.stats.gpu_hzb_time = None;
                    state.stats.gpu_egui_time = None;

                    // post effects read what a camera rendered: the scenes render into a texture then (the surface can not be read)
                    let surface = self.context.wgpu.surface_config();
                    let post_view = self.post_target.prepare(&self.context.wgpu, post_effects_needed(state), surface.width, surface.height);
                    let scene_view = post_view.as_ref().unwrap_or(&view);

                    let effective_run_mode = state.view_run_mode();
                    for scene in &mut state.scenes
                    {
                        if !scene.visible || !scene.active
                        {
                            continue;
                        }

                        if scene.render_item.is_none()
                        {
                            continue;
                        }

                        let mut render_item = scene.render_item.take();

                        let render_scene = get_render_item_mut::<Scene>(render_item.as_mut().unwrap());
                        render_scene.distance_sorting = state.rendering.distance_sorting;
                        render_scene.frustum_culling = state.rendering.frustum_culling;
                        render_scene.occlusion_culling = state.rendering.occlusion_culling;
                        render_scene.run_mode = effective_run_mode;

                        let mut start_time = Instant::now();
                        scene.notify_before_render_all();
                        state.stats.render_times.notify += take_elapsed_ms(&mut start_time);

                        // render scene
                        let render_results =  render_scene.render(&mut self.context.wgpu, scene_view, &msaa_view, &mut engine_encoder, scene);
                        let parts = render_scene.render_times;
                        let times = &mut state.stats.render_times;
                        times.prep += parts.prep;
                        times.shadows += parts.shadows;
                        times.cull += parts.cull;
                        times.passes += parts.passes;
                        start_time = Instant::now();

                        let (particles, particle_emitters) = render_scene.particle_stats();
                        state.stats.particles += particles;
                        state.stats.particle_emitters += particle_emitters;

                        scene.notify_after_render_all();
                        state.stats.render_times.notify += take_elapsed_ms(&mut start_time);

                        // update visibility info for cameras
                        for render_result in &render_results
                        {
                            if let Some(cam) = scene.get_camera_by_id_mut(render_result.camera_id)
                            {
                                cam.visible_nodes_last_frame = render_result.objects_visible.clone();
                            }
                        }

                        // all draw calls (camera passes + shadow passes)
                        state.stats.draw_calls += render_results.iter().map(|r| r.draw_calls).sum::<u32>() + render_scene.shadow_draw_calls;

                        // objects culled by the gpu occlusion check (async readback - a few frames behind)
                        state.stats.occlusion_culled_objects += render_results.iter().map(|r| r.objects_invisible.len() as u32).sum::<u32>();

                        // objects dropped by the cpu frustum culling
                        state.stats.frustum_culled_objects += render_results.iter().map(|r| r.objects_frustum_culled).sum::<u32>();

                        // shadow stats
                        state.stats.shadow_views += render_scene.shadow_views;
                        state.stats.shadow_draw_calls += render_scene.shadow_draw_calls;

                        // gpu pass timings (read back from the previous frame)
                        if let Some(gpu_times) = render_scene.gpu_pass_times()
                        {
                            if let Some(time) = gpu_times.shadow { state.stats.gpu_shadow_time = Some(state.stats.gpu_shadow_time.unwrap_or(0.0) + time); }
                            if let Some(time) = gpu_times.depth { state.stats.gpu_depth_time = Some(state.stats.gpu_depth_time.unwrap_or(0.0) + time); }
                            if let Some(time) = gpu_times.ssao { state.stats.gpu_ssao_time = Some(state.stats.gpu_ssao_time.unwrap_or(0.0) + time); }
                            if let Some(time) = gpu_times.color { state.stats.gpu_color_time = Some(state.stats.gpu_color_time.unwrap_or(0.0) + time); }
                            if let Some(time) = gpu_times.hzb { state.stats.gpu_hzb_time = Some(state.stats.gpu_hzb_time.unwrap_or(0.0) + time); }
                        }

                        // debug highlight visible occlusions
                        if state.debug.highlight_visible_occlusions
                        {
                            let all_highlighted = render_results.iter().flat_map(|r| r.objects_visible.iter()).cloned().collect();
                            highlight_and_unhighlight_scene_meshes(scene, &all_highlighted);
                            console_debug!("Highlighted {} visible occluded objects", all_highlighted.len());
                        }

                        state.stats.render_times.results += take_elapsed_ms(&mut start_time);

                        scene.render_item = render_item;
                    }

                    if post_view.is_some()
                    {
                        self.post_target.present(&mut engine_encoder, &view);
                    }

                    state.stats.engine_render_time = engine_render_time.elapsed().as_micros() as f32 / 1000.0;
                }

                // render egui - the editor ui or the ui of the game
                {
                    let now = Instant::now();

                    if self.editor_visible() || self.app_ui
                    {
                        self.context.egui.render(&mut self.context.wgpu, &view, &mut egui_encoder);

                        // gpu time of the egui pass (read back from the previous frame)
                        state.stats.gpu_egui_time = self.context.egui.gpu_render_time();
                    }
                    else
                    {
                        // the main window paints no ui - only the own windows of the editor
                        self.context.egui.flush_textures();
                    }
                    state.stats.egui_render_time = now.elapsed().as_micros() as f32 / 1000.0;
                }
            }
            self.context.wgpu.submit_commands(vec![engine_encoder, egui_encoder]);
            self.context.wgpu.end_render(output);

            crate::notify_observable!(&mut self.context, on_after_render);
        }
        else
        {
            // the update goes on (a network game too), its gpu writes go out without a frame
            self.context.wgpu.flush_without_frame();
            // nothing waits for the display's refresh then: else as many updates as the cpu manages
            #[cfg(not(target_arch = "wasm32"))]
            {
                std::thread::sleep(HIDDEN_FRAME.saturating_sub(self.hidden_frame_at.elapsed()));
                self.hidden_frame_at = Instant::now();
            }
        }


        // ******************** screenshot ********************
        {
            let save_screenshot = self.context.state.borrow().debug.save_screenshot;

            if save_screenshot
            {
                //let target_size: Option<(u32, u32)> = Some((256, 256));
                let target_size: Option<(u32, u32)> = None;

                let original_size = { let state = self.context.state.borrow(); (state.width, state.height) };
                let render_size = target_size.unwrap_or(original_size);

                // resize all scenes (depth buffer, cameras, hzb) to the given resolution
                let resize_scenes = |wgpu: &mut WGpu, state: &mut State, width: u32, height: u32|
                {
                    // move scenes out of state to avoid multiple mut borrows during update
                    let mut scenes = vec![];
                    swap(&mut state.scenes, &mut scenes);

                    for scene in &mut scenes
                    {
                        if scene.render_item.is_none()
                        {
                            continue;
                        }

                        scene.update_resolution(width, height);

                        let mut render_item = scene.render_item.take();
                        let render_scene = get_render_item_mut::<Scene>(render_item.as_mut().unwrap());
                        render_scene.resize(wgpu, scene, width, height);
                        render_scene.update(wgpu, state, scene);
                        scene.render_item = render_item;
                    }

                    swap(&mut scenes, &mut state.scenes);
                };

                // switch to the custom render resolution
                if target_size.is_some()
                {
                    resize_scenes(&mut self.context.wgpu, &mut self.context.state.borrow_mut(), render_size.0, render_size.1);
                }

                let (buffer_dimensions, output_buffer, texture, view, msaa_view) = self.context.wgpu.start_offscreen_render(target_size);
                let mut encoder = self.context.wgpu.create_command_encoder();
                {
                    let state = &mut *(self.context.state.borrow_mut());

                    let effective_run_mode = state.view_run_mode();
                    for scene in &mut state.scenes
                    {
                        if !scene.visible || !scene.active
                        {
                            continue;
                        }

                        let mut render_item = scene.render_item.take();

                        let render_scene = get_render_item_mut::<Scene>(render_item.as_mut().unwrap());
                        render_scene.distance_sorting = state.rendering.distance_sorting;
                        render_scene.frustum_culling = state.rendering.frustum_culling;
                        render_scene.occlusion_culling = state.rendering.occlusion_culling;
                        render_scene.run_mode = effective_run_mode;
                        render_scene.render(&mut self.context.wgpu, &view, &msaa_view, &mut encoder, scene);

                        scene.render_item = render_item;
                    }

                    // egui overlay
                    #[cfg(feature = "editor")]
                    if let Some(editor_gui) = &mut self.editor_gui
                    {
                        if editor_gui.editor_state.visible
                        {
                            // when rendering off-screen at a custom size, the egui layout and its scissor rects
                            // must match the render target, so temporarily switch the screen descriptor size.
                            let prev_egui_size = self.context.egui.screen_descriptor.size_in_pixels;
                            if target_size.is_some()
                            {
                                self.context.egui.screen_descriptor.size_in_pixels = [render_size.0, render_size.1];
                            }

                            // re-create the GUI output for the new render target size and render
                            let gui_output = editor_gui.build_gui(state, &self.context.window, &mut self.context.egui, target_size);
                            self.context.egui.set_output(gui_output, &self.context.window);
                            self.context.egui.render(&mut self.context.wgpu, &view, &mut encoder);

                            // restore the window size for the normal frames
                            self.context.egui.screen_descriptor.size_in_pixels = prev_egui_size;
                        }
                    }
                }

                // app ui
                if self.app_ui
                {
                    if target_size.is_some()
                    {
                        let prev_egui_size = self.context.egui.screen_descriptor.size_in_pixels;
                        self.context.egui.screen_descriptor.size_in_pixels = [render_size.0, render_size.1];

                        let gui_output = self.build_app_ui(render_size);
                        self.context.egui.set_output(gui_output, &self.context.window);
                        self.context.egui.render(&mut self.context.wgpu, &view, &mut encoder);

                        self.context.egui.screen_descriptor.size_in_pixels = prev_egui_size;
                    }
                    // window size: repaint the egui output of this frame as it is
                    else if self.context.egui.output.is_some()
                    {
                        self.context.egui.render(&mut self.context.wgpu, &view, &mut encoder);
                    }
                }

                let img_data = self.context.wgpu.end_offscreen_render(buffer_dimensions, output_buffer, texture, encoder);

                // exports have no data folder - it is made here, a failed save (read only folder) is only logged
                if let Err(error) = std::fs::create_dir_all("data")
                {
                    console_error!("screenshot: can not create the data folder: {}", error);
                }
                for path in ["data/screenshot.png", "data/screenshot.webp"]
                {
                    match img_data.save(path)
                    {
                        Ok(()) => { console_log!("screenshot: {}", path); },
                        Err(error) => { console_error!("screenshot: can not save {}: {}", path, error); },
                    }
                }

                let state = &mut *(self.context.state.borrow_mut());

                // restore the original (window) resolution
                if target_size.is_some()
                {
                    resize_scenes(&mut self.context.wgpu, state, original_size.0, original_size.1);
                }

                state.debug.save_screenshot = false;
            }
        }


        // ******************** update inputs ********************
        {
            let state = &mut *(self.context.state.borrow_mut());
            state.io.input_manager.update();
        }


        // ******************** game mouse capture ********************
        #[cfg(not(feature = "editor"))]
        self.update_game_mouse_capture();


        // ******************** mouse visibility ********************
        {
            let state = &mut *(self.context.state.borrow_mut());
            let (visible, _) = state.io.input_manager.mouse.visible.consume_borrow();

            let captured = !*visible && state.in_focus;
            if captured != self.mouse_captured
            {
                self.mouse_captured = captured;
                self.context.window.set_cursor_visible(!captured);
                if let Some(blank) = &self.blank_cursor
                {
                    if captured { self.context.window.set_cursor(blank.clone()); } else { self.context.window.set_cursor(CursorIcon::Default); }
                }

                if !captured
                {
                    _ = self.context.window.set_cursor_grab(CursorGrabMode::None);
                }
                else
                {
                    // windows' lock holds the cursor where it is - into the middle first (back from alt tab it sat outside, clicks hit other windows);
                    // centering every frame instead kept the cursor from leaving on alt tab
                    if cfg!(windows)
                    {
                        let size = self.context.window.inner_size();
                        _ = self.context.window.set_cursor_position(PhysicalPosition::new(size.width as f64 / 2.0, size.height as f64 / 2.0));
                    }
                    // locked first: wayland only lets the app set the position of a locked cursor - x11 can only confine it (centered every frame)
                    self.mouse_locked = self.context.window.set_cursor_grab(CursorGrabMode::Locked).is_ok();
                    if !self.mouse_locked
                    {
                        self.context.window.set_cursor_grab(CursorGrabMode::Confined).unwrap_or_else(|e|
                        {
                            console_error!("Failed to grab position: {:?}", e);
                        });
                    }
                }
            }

            let confine = !captured && state.in_focus && self.app_ui && self.context.window.fullscreen().is_some() && !cfg!(target_arch = "wasm32");
            if confine != self.mouse_confined
            {
                self.mouse_confined = confine;
                if confine { _ = self.context.window.set_cursor_grab(CursorGrabMode::Confined); }
                else if !captured { _ = self.context.window.set_cursor_grab(CursorGrabMode::None); }
            }
        }


        // ******************** reset global change tracker ********************
        {
            let state = &mut *(self.context.state.borrow_mut());
            state.io.audio_device.write().unwrap().data.consume_change();
        }


        // ******************** frame time ********************
        {
            let state = &mut *(self.context.state.borrow_mut());
            state.stats.frame_time = frame_time.elapsed().as_micros() as f32 / 1000.0;
            state.stats.frame_times.push_back(frame_time.elapsed().as_micros() as f32);

            // cpu-only fps estimate without the editor overhead (the editor is not part of a game build)
            state.stats.fps_cpu_absolute = (1000.0 / (state.stats.engine_update_time + state.stats.engine_render_time + state.stats.app_update_time)) as u32;

            // gpu-only fps estimate without the editor overhead (egui pass excluded)
            // based on the summed pass times of the last read back frame
            let gpu_total = state.stats.gpu_shadow_time.unwrap_or(0.0) + state.stats.gpu_depth_time.unwrap_or(0.0) + state.stats.gpu_color_time.unwrap_or(0.0) + state.stats.gpu_hzb_time.unwrap_or(0.0);
            state.stats.fps_gpu_absolute = if gpu_total > 0.0 { Some((1000.0 / gpu_total) as u32) } else { None };

            // frame update
            state.stats.frame += 1;
        }
    }

    pub fn exit(&mut self)
    {
        if let Some(mut app) = self.project_app.take()
        {
            app.exit(&mut self.context);
        }

        crate::notify_observable!(&mut self.context, on_exit);
    }

    pub fn check_exit(&mut self) -> bool
    {
        let state = self.context.state.borrow();
        state.exit || (state.stop_request && !self.has_editor())
    }

    fn has_editor(&self) -> bool
    {
        #[cfg(feature = "editor")]
        if self.editor_gui.is_some()
        {
            return true;
        }

        false
    }

    pub fn request_exit(&mut self) -> bool
    {
        if let Some(app) = &mut self.project_app
        {
            if !app.request_exit(&mut self.context)
            {
                return false;
            }
        }

        true
    }

    // the project app runs while playing - created on the switch to Play, ended on the switch back
    fn editor_visible(&self) -> bool
    {
        #[cfg(feature = "editor")]
        if let Some(editor_gui) = &self.editor_gui
        {
            return editor_gui.editor_state.visible;
        }

        false
    }

    // one egui pass per frame: the editor ui (or only its own windows in play mode) and the ui of the apps while the editor ui is hidden
    fn build_ui(&mut self)
    {
        let now = Instant::now();
        let editor_visible = self.editor_visible();
        self.app_ui = !editor_visible && self.project_app.is_some();

        #[cfg(not(feature = "editor"))]
        if !self.app_ui
        {
            return;
        }

        let ctx = self.context.egui.ctx.clone();
        let window = self.context.window.clone();
        let mut raw_input = self.context.egui.take_input(&window);

        // ensure egui always knows the window has focus so text cursor blinks correctly
        if editor_visible
        {
            raw_input.focused = true;
        }

        let app_ui = self.app_ui;
        #[cfg_attr(not(feature = "editor"), allow(unused_mut))]
        let mut editor_ui_time = 0.0;
        let mut app_ui_time = 0.0;
        let output = ctx.run_ui(raw_input, |ui|
        {
            #[cfg(feature = "editor")]
            if let Some(editor_gui) = &mut self.editor_gui
            {
                let now = Instant::now();
                let state = &mut *self.context.state.borrow_mut();
                editor_gui.ui(ui, state);
                editor_ui_time += now.elapsed().as_micros() as f32 / 1000.0;
            }

            if app_ui
            {
                let now = Instant::now();
                if let Some(app) = &mut self.project_app { app.ui(&mut self.context, ui); }
                app_ui_time = now.elapsed().as_micros() as f32 / 1000.0;
            }
        });

        #[cfg(feature = "editor")]
        if let Some(editor_gui) = &mut self.editor_gui
        {
            let now = Instant::now();
            let state = &mut *self.context.state.borrow_mut();
            editor_gui.after_ui(state, &ctx);
            editor_ui_time += now.elapsed().as_micros() as f32 / 1000.0;
        }

        // a hidden game mouse stays hidden - egui-winit shows the cursor again whenever it applies its cursor icon
        let mut platform_output = output.platform_output.clone();
        if !*self.context.state.borrow().io.input_manager.mouse.visible.get_ref()
        {
            platform_output.cursor_icon = egui::CursorIcon::None;
        }
        self.context.egui.ui_state.handle_platform_output(&window, platform_output);
        self.context.egui.set_output(output, &window);

        let stats = &mut self.context.state.borrow_mut().stats;
        stats.egui_update_time = now.elapsed().as_micros() as f32 / 1000.0;
        stats.editor_ui_time = editor_ui_time;
        stats.app_ui_time = app_ui_time;
    }

    // ui of the apps laid out at a custom size (off-screen render like screenshots)
    fn build_app_ui(&mut self, render_size: (u32, u32)) -> egui::FullOutput
    {
        let window = self.context.window.clone();
        let mut raw_input = self.context.egui.take_input(&window);

        let pixels_per_point = self.context.egui.screen_descriptor.pixels_per_point;
        raw_input.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(render_size.0 as f32 / pixels_per_point, render_size.1 as f32 / pixels_per_point)));

        let ctx = self.context.egui.ctx.clone();
        ctx.run_ui(raw_input, |ui|
        {
            if let Some(app) = &mut self.project_app { app.ui(&mut self.context, ui); }
        })
    }

    fn update_project_app(&mut self)
    {
        let playing = self.context.state.borrow().run_mode.runs_game_logic();

        if playing && !self.project_app_started
        {
            self.project_app_started = true;

            if let Some(mut app) = self.create_project_app()
            {
                app.init(&mut self.context);

                let ready: Vec<u32> =
                {
                    let state = self.context.state.borrow();
                    state.scenes.iter().filter(|scene| !scene.is_engine_internal() && scene.is_loaded()).map(|scene| scene.id).collect()
                };

                for scene_id in ready
                {
                    app.scene_loaded(&mut self.context, scene_id);
                }

                self.project_app = Some(app);
            }
        }
        else if !playing && self.project_app_started
        {
            self.project_app_started = false;

            if let Some(mut app) = self.project_app.take()
            {
                app.exit(&mut self.context);
            }

            // the post effects of the game end with it
            let state = &mut *(self.context.state.borrow_mut());
            for scene in &mut state.scenes
            {
                for cam in &mut scene.cameras
                {
                    cam.post_effects.clear();
                }
            }
        }
    }

    // before update_project_app: a project app created this frame gets the ready scenes from its init
    fn notify_scenes_loaded(&mut self)
    {
        let unloaded = std::mem::take(&mut self.context.state.borrow_mut().unloaded_scenes);

        for scene_id in unloaded
        {
            if let Some(app) = &mut self.project_app
            {
                app.scene_unloaded(&mut self.context, scene_id);
            }
        }

        let loaded = std::mem::take(&mut self.context.state.borrow_mut().loaded_scenes);

        for scene_id in loaded
        {
            // without the editor nobody else gives a scene without cameras one (the project load does it for its scenes)
            #[cfg(not(feature = "editor"))]
            if let Some(scene) = self.context.state.borrow_mut().find_scene_by_id_mut(scene_id).filter(|scene| scene.cameras.is_empty())
            {
                scene.add_default_lights_and_cam();
            }

            if let Some(app) = &mut self.project_app
            {
                app.scene_loaded(&mut self.context, scene_id);
            }
        }
    }

    fn create_project_app(&mut self) -> Option<Box<dyn App>>
    {
        if let Some(factory) = project_app_factory()
        {
            return Some(factory());
        }

        // the editor loads the code of the project as shared library
        #[cfg(feature = "editor")]
        if let Some(editor_gui) = &mut self.editor_gui
        {
            return editor_gui.editor_state.project_code.create_app();
        }

        None
    }

    // the editor captures the mouse in play mode - without it the game does it, per InputSettings
    #[cfg(not(feature = "editor"))]
    fn game_capture_wanted(&self, state: &crate::state::state::State) -> bool
    {
        match state.input.mouse_capture
        {
            MouseCapture::Always => true,
            MouseCapture::Fullscreen => self.context.window.fullscreen().is_some(),
            MouseCapture::Never => false,
        }
    }

    #[cfg(not(feature = "editor"))]
    fn update_game_mouse_capture(&mut self)
    {
        let wanted = self.game_capture_wanted(&self.context.state.borrow());
        // the game takes the mouse again itself (its menu closed): a release by Esc ends - the web's pointer lock needs a click
        if wanted && !self.capture_was_wanted && !cfg!(target_arch = "wasm32")
        {
            self.mouse_released = false;
        }
        self.capture_was_wanted = wanted;
        let state = &mut *(self.context.state.borrow_mut());

        #[cfg(target_arch = "wasm32")]
        {
            let locked = web_sys::window().and_then(|w| w.document()).and_then(|d| d.pointer_lock_element()).is_some();
            if self.pointer_lock_seen && !locked
            {
                self.mouse_released = true;
            }
            self.pointer_lock_seen = locked && !self.mouse_released;
        }

        let visible = !state.hide_cursor && (!wanted || self.mouse_released);
        if *state.io.input_manager.mouse.visible.get_ref() != visible
        {
            state.io.input_manager.mouse.visible.set(visible);
        }
    }

    pub fn window_input(&mut self, event: &winit::event::WindowEvent)
    {
        // the click that brings a released mouse back (window left, Esc, focus lost) only captures it - the game does not get it (it fired a shot)
        let recapture_click = matches!(event, winit::event::WindowEvent::MouseInput { state: ElementState::Pressed, .. }) &&
        {
            let state = self.context.state.borrow();
            let hidden = !*state.io.input_manager.mouse.visible.get_ref();
            #[cfg(not(feature = "editor"))]
            let back = self.mouse_released && self.game_capture_wanted(&state);
            #[cfg(feature = "editor")]
            let back = !self.mouse_captured && hidden;
            back || hidden && self.focus_click_until.is_some_and(|until| Instant::now() < until)
        };

        if let winit::event::WindowEvent::Focused(focus) = event
        {
            self.focus_click_until = if *focus { Some(Instant::now() + std::time::Duration::from_millis(150)) } else { None };
        }

        // desktop: the focus back (alt tab) takes the mouse back at once - the browser's pointer lock needs a click
        #[cfg(not(feature = "editor"))]
        match event
        {
            winit::event::WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed && event.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape) => self.mouse_released = true,
            winit::event::WindowEvent::Focused(false) if cfg!(target_arch = "wasm32") => self.mouse_released = true,
            winit::event::WindowEvent::Focused(true) if !cfg!(target_arch = "wasm32") => self.mouse_released = false,
            winit::event::WindowEvent::MouseInput { state: ElementState::Pressed, .. } => self.mouse_released = false,
            winit::event::WindowEvent::Touch(touch) if touch.phase == winit::event::TouchPhase::Started => self.mouse_released = false,
            _ => {}
        }

        if recapture_click { return; }

        // the ui of the game gets every event, it takes only those over its widgets (or for a focused text field)
        let app_ui = self.app_ui;

        #[cfg(feature = "editor")]
        let egui_consumed = if let Some(editor_gui) = &mut self.editor_gui
        {
            if editor_gui.editor_state.visible || app_ui
            {
                self.context.egui.on_event(event, self.context.window.clone())
            }
            else
            {
                // keep egui's modifier state in sync while hidden, otherwise a Ctrl held on entering play mode stays stuck and turns the wheel into zoom
                if matches!(event, winit::event::WindowEvent::ModifiersChanged(_) | winit::event::WindowEvent::Focused(_))
                {
                    _ = self.context.egui.on_event(event, self.context.window.clone());
                }

                false
            }
        }
        else
        {
            app_ui && self.context.egui.on_event(event, self.context.window.clone())
        };

        #[cfg(not(feature = "editor"))]
        let egui_consumed = app_ui && self.context.egui.on_event(event, self.context.window.clone());


        // Always forward mouse button releases to the input manager, even if egui consumed the event.
        // Otherwise, if the user presses in the scene and releases over egui, the scene gets stuck
        // thinking a button is held, causing unwanted camera rotation.
        if egui_consumed
        {
            let global_state = &mut *(self.context.state.borrow_mut());

            match event
            {
                winit::event::WindowEvent::MouseInput { state: ElementState::Released, button, .. } =>
                {
                    let button = winit_map_mouse_button(button);
                    global_state.io.input_manager.mouse.set_button(button, false, global_state.stats.frame);
                },
                winit::event::WindowEvent::CursorMoved { .. } =>
                {
                    global_state.io.input_manager.mouse.invalidate_pos();
                },
                _ => {}
            }

            return;
        }
        else
        {
            let global_state = &mut *(self.context.state.borrow_mut());
            //let main_queue = global_state.main_thread_execution_queue.clone();

            match event
            {
                winit::event::WindowEvent::KeyboardInput { device_id: _, event, is_synthetic: _ } =>
                {
                    super::winit::learn_key_label(event);
                    let physical = winit_map_physical_key(&event.physical_key);
                    // games read keys by position (keyboard.set_physical), keys without a position (space, arrows, F-keys) by name
                    let mut key = if global_state.io.input_manager.keyboard.physical() && physical != Key::Unknown { physical } else { winit_map_key(&event.logical_key, event.location) };

                    // fall back to the physical (layout-independent) key when the logical key is mangled by the layout - e.g. ctrl+alt is treated as altgr on windows, breaking shortcuts like ctrl+alt+b
                    if key == Key::Unknown
                    {
                        key = physical;
                    }

                    if event.state == ElementState::Pressed
                    {
                        global_state.io.input_manager.keyboard.set_key(key, true, global_state.stats.frame);
                    }
                    else
                    {
                        global_state.io.input_manager.keyboard.set_key(key, false, global_state.stats.frame);
                    }
                },
                winit::event::WindowEvent::ModifiersChanged(modifiers_state) =>
                {
                    // TODO: Check if windows/linux is able to catch left/right difference
                    if is_mac()
                    {
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::LeftAlt, modifiers_state.lalt_state() == ModifiersKeyState::Pressed, global_state.stats.frame);
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::RightAlt, modifiers_state.ralt_state() == ModifiersKeyState::Pressed, global_state.stats.frame);

                        global_state.io.input_manager.keyboard.set_modifier(Modifier::LeftCtrl, modifiers_state.lcontrol_state() == ModifiersKeyState::Pressed, global_state.stats.frame);
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::RightCtrl, modifiers_state.rcontrol_state() == ModifiersKeyState::Pressed, global_state.stats.frame);

                        global_state.io.input_manager.keyboard.set_modifier(Modifier::LeftLogo, modifiers_state.lsuper_state() == ModifiersKeyState::Pressed, global_state.stats.frame);
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::RightLogo, modifiers_state.rsuper_state() == ModifiersKeyState::Pressed, global_state.stats.frame);

                        global_state.io.input_manager.keyboard.set_modifier(Modifier::LeftShift, modifiers_state.lshift_state() == ModifiersKeyState::Pressed, global_state.stats.frame);
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::RightShift, modifiers_state.rshift_state() == ModifiersKeyState::Pressed, global_state.stats.frame);
                    }
                    else
                    {
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::LeftAlt, modifiers_state.state().alt_key(), global_state.stats.frame);
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::RightAlt, modifiers_state.state().alt_key(), global_state.stats.frame);

                        global_state.io.input_manager.keyboard.set_modifier(Modifier::LeftCtrl, modifiers_state.state().control_key(), global_state.stats.frame);
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::RightCtrl, modifiers_state.state().control_key(), global_state.stats.frame);

                        global_state.io.input_manager.keyboard.set_modifier(Modifier::LeftLogo, modifiers_state.state().super_key(), global_state.stats.frame);
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::RightLogo, modifiers_state.state().super_key(), global_state.stats.frame);

                        global_state.io.input_manager.keyboard.set_modifier(Modifier::LeftShift, modifiers_state.state().shift_key(), global_state.stats.frame);
                        global_state.io.input_manager.keyboard.set_modifier(Modifier::RightShift, modifiers_state.state().shift_key(), global_state.stats.frame);
                    }
                },
                winit::event::WindowEvent::MouseInput { device_id: _, state, button, .. } =>
                {
                    let pressed;
                    match state
                    {
                        ElementState::Pressed => pressed = true,
                        ElementState::Released => pressed = false,
                    }

                    let button = winit_map_mouse_button(button);

                    global_state.io.input_manager.mouse.set_button(button, pressed, global_state.stats.frame);
                },
                winit::event::WindowEvent::MouseWheel { device_id: _, delta, phase: _, ..} =>
                {
                    match delta
                    {
                        winit::event::MouseScrollDelta::LineDelta(x, y) =>
                        {
                            global_state.io.input_manager.mouse.set_wheel_delta_x(*x);
                            global_state.io.input_manager.mouse.set_wheel_delta_y(*y);
                        },
                        winit::event::MouseScrollDelta::PixelDelta(delta) =>
                        {
                            // browsers/trackpads send physical pixels, ~100 logical px are one wheel notch (= one line)
                            let px_per_line = 100.0 * global_state.scale_factor;
                            global_state.io.input_manager.mouse.set_wheel_delta_x(delta.x as f32 / px_per_line);
                            global_state.io.input_manager.mouse.set_wheel_delta_y(delta.y as f32 / px_per_line);
                        },
                    }
                },
                winit::event::WindowEvent::CursorMoved { device_id: _, position, ..} =>
                {
                    let mut pos = Point2::<f32>::new(position.x as f32, position.y as f32);

                    // invert pos (because x=0, y=0 is bottom left and "normal" window is top left)
                    pos.y = global_state.height as f32 - pos.y;

                    global_state.io.input_manager.mouse.set_pos(pos, global_state.stats.frame, global_state.width, global_state.height);
                },
                winit::event::WindowEvent::CursorLeft { device_id: _ } =>
                {
                    global_state.io.input_manager.mouse.invalidate_pos();
                },
                winit::event::WindowEvent::Touch(touch) =>
                {
                    let mut pos = Point2::<f32>::new(touch.location.x as f32, touch.location.y as f32);

                    // invert pos (because x=0, y=0 is bottom left and "normal" window is top left)
                    pos.y = global_state.height as f32 - pos.y;

                    let mut force = None;
                    if let Some(touch_force) = touch.force
                    {
                        force = Some(touch_force.normalized() as f32);
                    }

                    let state = match touch.phase
                    {
                        winit::event::TouchPhase::Started => PointState::Down,
                        winit::event::TouchPhase::Moved => PointState::Move,
                        winit::event::TouchPhase::Ended => PointState::Up,
                        winit::event::TouchPhase::Cancelled => PointState::Up,
                    };

                    global_state.io.input_manager.touch.set(touch.id, pos, state, global_state.stats.frame, force);
                },
                winit::event::WindowEvent::Focused(focus) =>
                {
                    global_state.in_focus = *focus;
                    global_state.io.input_manager.reset();
                    // the layout may have been switched outside
                    if *focus { super::winit::read_layout_labels(); }
                },
                winit::event::WindowEvent::DroppedFile(path) =>
                {
                    if let Some(path) = path.to_str()
                    {
                        #[cfg(feature = "editor")]
                        if let Some(editor_gui) = &mut self.editor_gui
                        {
                            editor_gui.apply_external_asset_drag(global_state, path.to_string());
                        }

                        self.context.window.request_redraw();
                    }
                },
                _ => {}
            }
        }
    }

    // events of the other egui windows (e.g. the assets window) - they only drive their egui ui
    pub fn viewport_window_input(&mut self, window_id: WindowId, event: &winit::event::WindowEvent)
    {
        self.context.egui.on_viewport_window_event(window_id, event);
    }

    pub fn has_pending_viewport_windows(&self) -> bool
    {
        self.context.egui.has_pending_viewport_windows()
    }

    pub fn create_pending_viewport_windows(&mut self, event_loop: &ActiveEventLoop, icon: Option<Icon>)
    {
        self.context.egui.create_pending_viewport_windows(event_loop, &self.context.wgpu, icon);
    }

    // windows only: the transparent cursor for the captured mouse (winit needs the active event loop to make it)
    pub fn create_blank_cursor(&mut self, event_loop: &ActiveEventLoop)
    {
        if !cfg!(windows) || self.blank_cursor.is_some() { return; }
        if let Ok(source) = CustomCursor::from_rgba(vec![0u8; 4], 1, 1, 0, 0) { self.blank_cursor = Some(event_loop.create_custom_cursor(source)); }
    }

    pub fn device_input(&mut self, event: &winit::event::DeviceEvent)
    {
        let global_state = &mut *(self.context.state.borrow_mut());

        match event
        {
            winit::event::DeviceEvent::MouseMotion { delta } =>
            {
                let velocity = Vector2::<f32>::new(delta.0 as f32, -delta.1 as f32);
                global_state.io.input_manager.mouse.set_raw_velocity(velocity, global_state.stats.frame);
            },
            _ => {}
        }
    }

    pub fn update_done(&mut self)
    {
        // center mouse (needed on windows) - the web has the pointer lock and can not set the position
        if self.mouse_captured && !self.mouse_locked && !is_mac() && !cfg!(target_arch = "wasm32")
        {
            let window_size = self.context.window.inner_size();
            let center = PhysicalPosition::new(window_size.width as f64 / 2.0, window_size.height as f64 / 2.0);

            self.context.window.set_cursor_position(center).unwrap_or_else(|e|
            {
                console_error!("Failed to set mouse position: {:?}", e);
            });
        }
    }
}
// a camera that renders this frame has post effects (screenshots need no post target: their texture can be read)
fn post_effects_needed(state: &State) -> bool
{
    let run_mode = state.view_run_mode();

    state.scenes.iter().filter(|scene| scene.visible && scene.active && scene.render_item.is_some()).any(|scene|
    {
        scene.cameras.iter().any(|cam| scene.is_camera_active(cam, run_mode) && cam.post_effects.iter().any(PostEffect::is_active))
    })
}
