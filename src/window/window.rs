use std::sync::Arc;

use winit::application::ApplicationHandler;
#[cfg(not(target_arch = "wasm32"))]
use winit::dpi::LogicalSize;
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

use crate::interface::main_interface::MainInterface;

struct WindowApp
{
    interface: MainInterface,
    exited: bool,
}

impl WindowApp
{
    async fn new(window: Arc<Window>,) -> Self
    {
        let interface = MainInterface::new(window).await;
        Self
        {
            interface,
            exited: false,
        }
    }

    // gpu device lost: every new gpu object would panic -> the regular exit (the app saves), then the loop ends
    fn exit_on_device_lost(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) -> bool
    {
        let Some(reason) = self.interface.device_lost() else { return false; };

        if !self.exited
        {
            self.exited = true;
            crate::console_error!("gpu device lost ({}) - exiting", reason);
            event_loop.exit();
            self.interface.exit();
        }

        true
    }
}

// TODO: optimize this like https://github.com/rust-windowing/winit/releases/tag/v0.30.0
// inspired by: https://github.com/Dunrar/WebGpuTuts/tree/main

enum CustomEvent
{
    Initialized(WindowApp),
}

enum AppState
{
    // TODO: EventLoopProxy will no longer be required here once https://github.com/rust-windowing/winit/issues/3741 lands
    Uninitialized(EventLoopProxy<CustomEvent>),
    Initialized(WindowApp),
}

fn get_icon() -> Option<winit::window::Icon>
{
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::{fs::File, io::BufReader};
        use image::GenericImageView;
        use winit::window::Icon;

        // builds without the editor: icon.png next to the started .project (scripts/build.mjs takes it for the exe too), else the rustl logo
        let icon_path = crate::resources::resources::get_path("designs/logo/logo.png");
        #[cfg(not(feature = "editor"))]
        let icon_path = MainInterface::startup_project()
            .and_then(|project| std::path::Path::new(&project).parent().map(|dir| dir.join("icon.png").to_string_lossy().replace('\\', "/")))
            .filter(|path| crate::resources::resources::exists(path))
            .map_or(icon_path, |path| crate::resources::resources::get_path(&path));

        let icon = match File::open(icon_path)
        {
            Ok(file) =>
            {
                let reader = BufReader::new(file);
                match image::load(reader, image::ImageFormat::Png)
                {
                    Ok(img) =>
                    {
                        // a window icon needs no more than 256 px
                        let img = if img.width() > 256 { img.resize(256, 256, image::imageops::FilterType::Triangle) } else { img };
                        let rgba = img.to_rgba8();
                        let (width, height) = img.dimensions();
                        match Icon::from_rgba(rgba.into_raw(), width, height)
                        {
                            Ok(icon) => Some(icon),
                            Err(_) => None,
                        }
                    }
                    Err(_) => None,
                }
            }
            Err(_) => None,
        };

        return icon;
    }

    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

impl ApplicationHandler<CustomEvent> for AppState
{
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop)
    {
        match self
        {
            AppState::Uninitialized(event_loop_proxy) =>
            {
                let mut window_attrs = Window::default_attributes();
                window_attrs.title = "Rustl".to_string();
                window_attrs.resizable = true;
                window_attrs.window_icon = get_icon();

                #[cfg(not(target_arch = "wasm32"))]
                {
                    window_attrs.inner_size = Some(winit::dpi::Size::Logical(LogicalSize::new(1920.0, 1080.0)));
                    // RUSTL_WINDOW_RECT=x,y,w,h (logical px): the window's inside - x, y its top left corner on the desktop (macOS: under the title bar), w, h its size - several instances side by side
                    if let Some([x, y, w, h]) = std::env::var("RUSTL_WINDOW_RECT").ok().and_then(|v| <[f64; 4]>::try_from(v.split(',').filter_map(|p| p.trim().parse().ok()).collect::<Vec<f64>>()).ok())
                    {
                        window_attrs.position = Some(winit::dpi::Position::Logical(winit::dpi::LogicalPosition::new(x, y)));
                        window_attrs.inner_size = Some(winit::dpi::Size::Logical(LogicalSize::new(w, h)));
                    }
                    // RUSTL_WINDOW_BACKGROUND=1 (automated test runs): no focus on start, behind all other windows - no pop up, the mouse is not captured
                    if std::env::var("RUSTL_WINDOW_BACKGROUND").is_ok_and(|v| v == "1")
                    {
                        window_attrs.active = false;
                        window_attrs.window_level = winit::window::WindowLevel::AlwaysOnBottom;
                    }
                    let window = Arc::new(event_loop.create_window(window_attrs).unwrap());
                    let app = pollster::block_on(WindowApp::new(window));

                    //let proxy = event_loop_proxy.clone();

                    assert!(event_loop_proxy.send_event(CustomEvent::Initialized(app)).is_ok());
                }

                #[cfg(target_arch = "wasm32")]
                {
                    use winit::platform::web::WindowAttributesExtWebSys;

                    // no inner_size: winit would pin it as inline style, the css in index.html sizes the canvas
                    let window_attrs = window_attrs.with_append(true);
                    let window = Arc::new(event_loop.create_window(window_attrs).unwrap());

                    let event_loop_proxy = event_loop_proxy.clone();
                    wasm_bindgen_futures::spawn_local(async move
                    {
                        let app = WindowApp::new(window).await;
                        assert!(event_loop_proxy.send_event(CustomEvent::Initialized(app)).is_ok());
                    });
                }
            }
            AppState::Initialized(_) => {}
        }
    }

    fn window_event(&mut self, event_loop: &winit::event_loop::ActiveEventLoop, window_id: winit::window::WindowId, event: winit::event::WindowEvent, )
    {
        let app = match self
        {
            AppState::Initialized(app) => app,
            AppState::Uninitialized(_) => return,
        };

        if app.exit_on_device_lost(event_loop)
        {
            return;
        }

        // other egui windows (e.g. the assets window) - they are rendered with the main window
        if window_id != app.interface.window().id()
        {
            app.interface.viewport_window_input(window_id, &event);
            return;
        }

        match event
        {
            winit::event::WindowEvent::Resized(size) => app.interface.resize(Some(size.clone()), None),
            winit::event::WindowEvent::ScaleFactorChanged { scale_factor, .. } => app.interface.resize(None, Some(scale_factor.clone())),
            winit::event::WindowEvent::RedrawRequested =>
            {
                app.interface.create_blank_cursor(event_loop);
                app.interface.update();

                if app.exit_on_device_lost(event_loop)
                {
                    return;
                }

                if app.interface.check_exit()
                {
                    event_loop.exit();
                    app.interface.exit();
                }
                else
                {
                    // TODO: check vsync (check web)
                    // https://github.com/rust-windowing/winit/issues/2900
                    // https://github.com/sotrh/learn-wgpu/pull/560/files
                    //

                    app.interface.window().request_redraw();
                    app.interface.update_done();

                    // windows for new egui viewports (winit needs the active event loop)
                    if app.interface.has_pending_viewport_windows()
                    {
                        app.interface.create_pending_viewport_windows(event_loop, get_icon());
                    }
                }
            },
            winit::event::WindowEvent::CloseRequested =>
            {
                if app.interface.request_exit()
                {
                    event_loop.exit();
                    app.interface.exit();
                }
            },
            _ => app.interface.window_input(&event)
        }
    }

    fn device_event(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop, _device_id: winit::event::DeviceId, event: winit::event::DeviceEvent)
    {
        let app = match self
        {
            AppState::Initialized(app) => app,
            AppState::Uninitialized(_) => return,
        };

        app.interface.device_input(&event)
    }

    /*
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop)
    {
        self.window.request_redraw();
        //self.counter += 1;
    }
    */

    fn user_event(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop, user_event: CustomEvent,)
    {
        match user_event
        {
            CustomEvent::Initialized(app) =>
            {
                take_mut::take(self, |state| match state
                {
                    AppState::Uninitialized(_) =>
                    {
                        app.interface.window().request_redraw();
                        AppState::Initialized(app)
                    },
                    AppState::Initialized(_) => state,
                });

                // the web canvas gets its size asynchronously - resize events before this point were dropped
                #[cfg(target_arch = "wasm32")]
                if let AppState::Initialized(app) = self
                {
                    app.interface.resize(None, None);
                }
            }
        }
    }
}


pub fn run()
{
    #[cfg(target_arch = "wasm32")]
    {
        console_error_panic_hook::set_once();
        crate::resources::resources::resources_url();
    }

    #[cfg(target_os = "macos")]
    disable_autofill();

    let event_loop = winit::event_loop::EventLoop::with_user_event().build().unwrap();
    let mut app_state = AppState::Uninitialized(event_loop.create_proxy());

    #[cfg(not(target_arch = "wasm32"))]
    {
        event_loop.run_app(&mut app_state).unwrap();
    }

    #[cfg(target_arch = "wasm32")]
    {
        use winit::platform::web::EventLoopExtWebSys;

        event_loop.spawn_app(app_state);
    }
}

// macOS 26+: AppKit's AutoFill heuristics start an "AutoFill (<app>)" helper for the text input of the window, it often outlives the app
// and stays in the Dock "running in background" - registered default only, nothing is stored and a value set by the user still wins
#[cfg(target_os = "macos")]
fn disable_autofill()
{
    use objc2_foundation::{NSDictionary, NSNumber, NSObject, NSString, NSUserDefaults};

    let key = NSString::from_str("NSAutoFillHeuristicsEnabled");
    let off = NSNumber::new_bool(false);
    let value: &NSObject = &off;
    let defaults = NSDictionary::from_slices(&[&*key], &[&**value]);
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}
