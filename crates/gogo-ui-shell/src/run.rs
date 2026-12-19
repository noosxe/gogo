//! The winit loop (design 24 §2, §5). The main thread owns the window, the application and
//! the renderers; other threads only send events.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Icon, Window, WindowAttributes, WindowId};

use crate::clipboard::Clipboard;
use crate::cpu::CpuWindow;
use crate::ime::Wanted;
use crate::input::Translator;
use crate::output::{self, Output, Recovery};
use crate::watch::{self, Watch};
use crate::{
    Presented, RenderError, RendererChoice, ShellApp, ShellError, WindowOptions, WindowRenderer,
    WindowTarget,
};

/// What other threads send to the main one.
#[derive(Debug)]
enum UserEvent {
    Wake,
    FilesChanged,
    Access(accesskit_winit::Event),
}

impl From<accesskit_winit::Event> for UserEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        UserEvent::Access(event)
    }
}

/// Wakes the main thread from any other. Calls made before it has woken become one.
#[derive(Debug, Clone)]
pub struct Waker {
    proxy: EventLoopProxy<UserEvent>,
    pending: Arc<AtomicBool>,
}

impl Waker {
    /// Has [`ShellApp::wake`] called on the main thread. Does nothing once the loop is
    /// gone.
    pub fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            let _ = self.proxy.send_event(UserEvent::Wake);
        }
    }
}

/// The event loop, before it runs. It is made first so that the application can have its
/// [`Waker`].
#[derive(Debug)]
pub struct Shell {
    event_loop: EventLoop<UserEvent>,
    pending: Arc<AtomicBool>,
}

impl Shell {
    /// Connects to the window system. On macOS this must be the main thread.
    ///
    /// # Errors
    /// [`ShellError::EventLoop`] when there is none.
    pub fn new() -> Result<Shell, ShellError> {
        Ok(Shell {
            event_loop: EventLoop::with_user_event().build()?,
            pending: Arc::default(),
        })
    }

    /// The waker for this loop.
    pub fn waker(&self) -> Waker {
        Waker {
            proxy: self.event_loop.create_proxy(),
            pending: Arc::clone(&self.pending),
        }
    }

    /// Opens the window and runs until it is closed.
    ///
    /// # Errors
    /// [`ShellError`] when there is no window or no renderer.
    pub fn run<A: ShellApp>(self, app: A, choice: RendererChoice) -> Result<(), ShellError> {
        let mut runner = Runner {
            app,
            choice,
            proxy: self.event_loop.create_proxy(),
            pending: self.pending,
            open: None,
            watch: None,
            error: None,
            started: Instant::now(),
            input: Translator::default(),
        };
        self.event_loop.run_app(&mut runner)?;
        match runner.error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

type AnyOutput = Output<Box<dyn WindowRenderer>, CpuWindow>;

/// The open window.
struct Open {
    // Dropped before the window. Opened with it: the Wayland one has to see the seat's
    // input before it may write.
    clipboard: Option<Clipboard>,
    // Dropped before the window.
    output: Option<AnyOutput>,
    accessibility: accesskit_winit::Adapter,
    window: Arc<Window>,
    /// What the input method was last told.
    ime: Wanted,
    /// The scale of the last frame that reached the display.
    shown_scale: Option<f64>,
    /// The GPU renderer was made again and has not presented since.
    remade: bool,
    /// Cached images are out of date and no frame has been presented since.
    images_stale: bool,
    /// A CPU frame failed and was asked for again.
    cpu_retried: bool,
}

impl Open {
    /// The scale of what is on the display, which pointer positions are read at.
    fn input_scale(&self) -> f64 {
        self.shown_scale
            .unwrap_or_else(|| self.window.scale_factor())
    }
}

struct Runner<A> {
    app: A,
    choice: RendererChoice,
    proxy: EventLoopProxy<UserEvent>,
    pending: Arc<AtomicBool>,
    open: Option<Open>,
    watch: Option<Watch>,
    error: Option<ShellError>,
    /// The zero of the clock input and presented frames are timed on.
    started: Instant,
    input: Translator,
}

fn attributes(options: &WindowOptions) -> WindowAttributes {
    let mut attributes = Window::default_attributes()
        .with_title(options.title.clone())
        .with_inner_size(LogicalSize::new(options.size.0, options.size.1))
        // The accessibility adapter must exist before the window is shown.
        .with_visible(false);
    if let Some((width, height)) = options.min_size {
        attributes = attributes.with_min_inner_size(LogicalSize::new(width, height));
    }
    // An icon that is not well-formed is no icon.
    if let Some(icon) = &options.icon
        && let Ok(icon) = Icon::from_rgba(icon.rgba.clone(), icon.width, icon.height)
    {
        attributes = attributes.with_window_icon(Some(icon));
    }
    #[cfg(target_os = "linux")]
    {
        // The Wayland app id; X11 reads the same field as its class.
        use winit::platform::wayland::WindowAttributesExtWayland;
        attributes = attributes.with_name(options.app_id.clone(), options.app_id.clone());
    }
    attributes
}

fn make_gpu<A: ShellApp>(
    app: &mut A,
    window: &Arc<Window>,
) -> Result<Box<dyn WindowRenderer>, RenderError> {
    let size = window.inner_size();
    app.gpu(WindowTarget(Arc::clone(window)), size.width, size.height)
}

fn make_cpu<A: ShellApp>(app: &mut A, window: &Arc<Window>) -> Result<CpuWindow, RenderError> {
    let renderer = app.cpu();
    Ok(CpuWindow::new(WindowTarget(Arc::clone(window)), renderer)?)
}

fn make_output<A: ShellApp>(
    app: &mut A,
    window: &Arc<Window>,
    choice: RendererChoice,
) -> Result<AnyOutput, RenderError> {
    output::open(
        choice,
        app,
        |app| make_gpu(app, window),
        |app| make_cpu(app, window),
    )
}

/// Whether a window event by itself asks for a frame. Input is translated and handled
/// before this, and the application says whether that changed anything.
fn asks_for_frame(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. }
            | WindowEvent::Occluded(false)
    )
}

/// Tells the application about a frame only when it is on its way to the screen. Returns
/// whether it wants another.
fn report_shown(
    app: &mut impl ShellApp,
    drawn: &Result<Presented, RenderError>,
    at: Duration,
    renderer: &'static str,
) -> bool {
    matches!(drawn, Ok(Presented::Shown)) && app.presented(at, renderer)
}

/// Runs the application's timer if its deadline has come, and says how long the loop may
/// sleep: until the next deadline, or until something happens.
fn before_sleep(app: &mut impl ShellApp, started: Instant, now: Instant) -> (ControlFlow, bool) {
    let elapsed = now.saturating_duration_since(started);
    let due = app.next_deadline().is_some_and(|d| d <= elapsed);
    let redraw = due && app.timer(elapsed);
    // A deadline still past is not waited for: the loop would spin on it.
    let until = app
        .next_deadline()
        .filter(|d| *d > elapsed)
        .and_then(|d| started.checked_add(d));
    (
        until.map_or(ControlFlow::Wait, ControlFlow::WaitUntil),
        redraw,
    )
}

impl<A: ShellApp> Runner<A> {
    fn stop(&mut self, event_loop: &ActiveEventLoop, error: ShellError) {
        self.error = Some(error);
        event_loop.exit();
    }

    /// What the application may want after an input: the clipboard written or read.
    fn after_input(&mut self) {
        if let Some(open) = &mut self.open {
            open.ime
                .tell(&open.window, self.app.ime_area(), open.input_scale());
        }
        let copied = self.app.copied();
        let paste = self.app.wants_paste();
        if copied.is_none() && !paste {
            return;
        }
        let Some(open) = &mut self.open else { return };
        if open.clipboard.is_none() {
            open.clipboard = Clipboard::open(&open.window);
        }
        match (&mut open.clipboard, copied) {
            (Some(clipboard), Some(text)) => clipboard.set_text(&text),
            (None, Some(_)) => tracing::warn!("no clipboard: what was copied is lost"),
            (_, None) => {}
        }
        if !paste {
            return;
        }
        let text = open.clipboard.as_mut().and_then(Clipboard::text);
        if self.app.pasted(text) {
            self.redraw();
        }
    }

    fn redraw(&self) {
        if let Some(open) = &self.open {
            open.window.request_redraw();
        }
    }

    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<(), ShellError> {
        let window = Arc::new(event_loop.create_window(attributes(&self.app.window()))?);
        let accessibility = accesskit_winit::Adapter::with_event_loop_proxy(
            event_loop,
            &window,
            self.proxy.clone(),
        );
        window.set_visible(true);
        let clipboard = Clipboard::open(&window);
        let output =
            make_output(&mut self.app, &window, self.choice).map_err(ShellError::Renderer)?;
        window.request_redraw();
        self.open = Some(Open {
            clipboard,
            output: Some(output),
            accessibility,
            window,
            ime: Wanted::default(),
            shown_scale: None,
            remade: false,
            images_stale: false,
            cpu_retried: false,
        });
        if let Some(dir) = self.app.watch() {
            let proxy = self.proxy.clone();
            let changed = move || {
                let _ = proxy.send_event(UserEvent::FilesChanged);
            };
            match watch::watch(&dir, changed) {
                Ok(watch) => self.watch = Some(watch),
                // The window still works, without reloading.
                Err(e) => tracing::warn!("not watching {:?}: {:?}", dir, e.to_string()),
            }
        }
        Ok(())
    }

    fn draw(&mut self, event_loop: &ActiveEventLoop) {
        let Some(open) = &mut self.open else { return };
        let PhysicalSize { width, height } = open.window.inner_size();
        if width == 0 || height == 0 {
            return;
        }
        let Some(output) = &mut open.output else {
            return;
        };
        let scale = open.window.scale_factor();
        let logical = |v: u32| (f64::from(v) / scale) as f32;
        let mut frame = self.app.frame(logical(width), logical(height), scale);
        // The application may zoom: from here on it is the frame's scale.
        let scale = frame.scale;
        open.images_stale |= frame.images_changed;
        frame.images_changed = open.images_stale;

        let window = &open.window;
        let mut before_present = || window.pre_present_notify();
        let (name, drawn) = match output {
            Output::Gpu(gpu) => {
                if frame.images_changed {
                    gpu.clear_images();
                }
                let drawn = gpu.resize(width, height).and_then(|()| {
                    gpu.present(frame.list, frame.images, scale, &mut before_present)
                });
                (gpu.name(), drawn)
            }
            Output::Cpu(cpu) => (
                cpu.name(),
                cpu.present(&frame, scale, (width, height), &mut before_present),
            ),
        };

        if matches!(drawn, Ok(Presented::Shown)) {
            open.shown_scale = Some(scale);
        }
        let again = report_shown(&mut self.app, &drawn, self.started.elapsed(), name);
        match drawn {
            Ok(Presented::Shown) => {
                // The frame may have moved the caret, or brought a field or took it.
                open.ime.tell(&open.window, self.app.ime_area(), scale);
                open.remade = false;
                open.cpu_retried = false;
                open.images_stale = false;
                let app = &mut self.app;
                open.accessibility
                    .update_if_active(|| app.accessibility_tree());
                if again {
                    open.window.request_redraw();
                }
            }
            Ok(Presented::Skipped) => {}
            Err(e) if matches!(output, Output::Cpu(_)) => {
                // Nothing to fall back to: once more, then wait for the next event.
                tracing::error!("the frame could not be drawn: {e:?}");
                if !open.cpu_retried {
                    open.cpu_retried = true;
                    open.window.request_redraw();
                }
            }
            Err(e) => self.recover(event_loop, e),
        }
    }

    /// The GPU renderer failed on a frame.
    fn recover(&mut self, event_loop: &ActiveEventLoop, error: RenderError) {
        let Some(open) = &mut self.open else { return };
        let recovery = output::recover(self.choice, open.remade);
        tracing::warn!("the GPU renderer failed ({recovery:?}): {error:?}");
        // The old surface must be gone before another is made for the window.
        open.output = None;
        let made = match recovery {
            Recovery::Remake => {
                open.remade = true;
                make_output(&mut self.app, &open.window, self.choice)
            }
            Recovery::UseCpu => make_cpu(&mut self.app, &open.window).map(Output::Cpu),
            Recovery::Stop => Err(error),
        };
        match made {
            Ok(output) => {
                open.output = Some(output);
                open.window.request_redraw();
            }
            Err(e) => self.stop(event_loop, ShellError::Renderer(e)),
        }
    }
}

impl<A: ShellApp> ApplicationHandler<UserEvent> for Runner<A> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.open.is_none()
            && let Err(e) = self.start(event_loop)
        {
            self.stop(event_loop, e);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(open) = &mut self.open else { return };
        if open.window.id() != id {
            return;
        }
        open.accessibility.process_event(&open.window, &event);
        if let Some(input) = self.input.translate(&event, open.input_scale()) {
            let at = self.started.elapsed();
            let typed = self.input.text(&event);
            let mut redraw = self.app.input(input, at);
            if let Some(typed) = typed {
                redraw |= self.app.input(typed, at);
            }
            if redraw {
                open.window.request_redraw();
            }
            self.after_input();
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                if self.app.close_requested() {
                    event_loop.exit();
                } else if let Some(open) = &self.open {
                    open.window.request_redraw();
                }
            }
            ref e if asks_for_frame(e) => open.window.request_redraw(),
            WindowEvent::Occluded(true) => {
                if self.app.occluded() {
                    open.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => self.draw(event_loop),
            _ => {}
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        let redraw = match event {
            UserEvent::Wake => {
                // Cleared first: a change made while the application reads wakes again.
                self.pending.store(false, Ordering::Release);
                self.app.wake()
            }
            UserEvent::FilesChanged => self.app.files_changed(),
            UserEvent::Access(event) => match event.window_event {
                accesskit_winit::WindowEvent::InitialTreeRequested => {
                    if let Some(open) = &mut self.open {
                        let app = &mut self.app;
                        open.accessibility
                            .update_if_active(|| app.accessibility_tree());
                    }
                    false
                }
                accesskit_winit::WindowEvent::ActionRequested(request) => {
                    let redraw = self
                        .app
                        .accessibility_action(request, self.started.elapsed());
                    self.after_input();
                    redraw
                }
                accesskit_winit::WindowEvent::AccessibilityDeactivated => false,
            },
        };
        if redraw {
            self.redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let (flow, redraw) = before_sleep(&mut self.app, self.started, Instant::now());
        event_loop.set_control_flow(flow);
        if redraw {
            self.redraw();
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.watch = None;
        self.open = None;
    }
}

#[cfg(test)]
mod tests {
    use gogo_ui_scene::{DisplayList, MemoryStore};
    use winit::dpi::PhysicalPosition;
    use winit::window::Theme;

    use super::*;
    use crate::{Frame, PixelRenderer};

    struct Counting {
        list: DisplayList,
        images: MemoryStore,
        presented: usize,
    }

    impl ShellApp for Counting {
        fn window(&self) -> WindowOptions {
            WindowOptions {
                title: String::new(),
                app_id: String::new(),
                size: (1.0, 1.0),
                min_size: None,
                icon: None,
            }
        }

        fn frame(&mut self, _width: f32, _height: f32, _scale: f64) -> Frame<'_> {
            Frame {
                list: &self.list,
                images: &self.images,
                images_changed: false,
                scale: 1.0,
            }
        }

        fn gpu(
            &mut self,
            _target: WindowTarget,
            _width: u32,
            _height: u32,
        ) -> Result<Box<dyn WindowRenderer>, RenderError> {
            Err("none".into())
        }

        fn cpu(&mut self) -> Box<dyn PixelRenderer> {
            unreachable!("no window is opened")
        }

        fn presented(&mut self, _at: Duration, _renderer: &'static str) -> bool {
            self.presented += 1;
            true
        }
    }

    #[test]
    fn only_a_change_of_the_window_asks_for_a_frame() {
        for event in [
            WindowEvent::Resized(PhysicalSize::new(800, 600)),
            WindowEvent::Occluded(false),
        ] {
            assert!(asks_for_frame(&event), "{event:?}");
        }
        for event in [
            WindowEvent::Occluded(true),
            WindowEvent::Focused(true),
            WindowEvent::Focused(false),
            WindowEvent::Moved(PhysicalPosition::new(1, 1)),
            WindowEvent::ThemeChanged(Theme::Dark),
            WindowEvent::HoveredFileCancelled,
        ] {
            assert!(!asks_for_frame(&event), "{event:?}");
        }
    }

    #[test]
    fn only_a_shown_frame_is_presented() {
        let mut app = Counting {
            list: DisplayList::blank(1.0, 1.0),
            images: MemoryStore::new(),
            presented: 0,
        };
        let skipped = Ok(Presented::Skipped);
        let failed = Err(RenderError::from("lost"));
        for drawn in [&skipped, &failed] {
            assert!(!report_shown(&mut app, drawn, Duration::ZERO, "cpu"));
        }
        assert_eq!(app.presented, 0);
        let shown = Ok(Presented::Shown);
        assert!(report_shown(&mut app, &shown, Duration::ZERO, "cpu"));
        assert_eq!(app.presented, 1);
    }

    #[derive(Default)]
    struct Timed {
        deadline: Option<Duration>,
        fired: Vec<Duration>,
        /// Leave the deadline where it is when it fires.
        stuck: bool,
    }

    impl ShellApp for Timed {
        fn window(&self) -> WindowOptions {
            unreachable!("not asked")
        }

        fn frame(&mut self, _width: f32, _height: f32, _scale: f64) -> Frame<'_> {
            unreachable!("not asked")
        }

        fn gpu(
            &mut self,
            _target: WindowTarget,
            _width: u32,
            _height: u32,
        ) -> Result<Box<dyn WindowRenderer>, RenderError> {
            unreachable!("not asked")
        }

        fn cpu(&mut self) -> Box<dyn PixelRenderer> {
            unreachable!("not asked")
        }

        fn next_deadline(&self) -> Option<Duration> {
            self.deadline
        }

        fn timer(&mut self, at: Duration) -> bool {
            self.fired.push(at);
            if !self.stuck {
                self.deadline = None;
            }
            true
        }
    }

    #[test]
    fn the_loop_sleeps_until_the_applications_deadline() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut app = Timed::default();
        // No deadline: asleep until something happens.
        assert_eq!(
            before_sleep(&mut app, start, at(1)),
            (ControlFlow::Wait, false)
        );
        app.deadline = Some(Duration::from_secs(30));
        assert_eq!(
            before_sleep(&mut app, start, at(2)),
            (ControlFlow::WaitUntil(at(30)), false)
        );
        assert!(app.fired.is_empty());
        assert_eq!(
            before_sleep(&mut app, start, at(30)),
            (ControlFlow::Wait, true)
        );
        assert_eq!(app.fired, [Duration::from_secs(30)]);
    }

    #[test]
    fn a_deadline_left_in_the_past_does_not_spin_the_loop() {
        let start = Instant::now();
        let mut app = Timed {
            deadline: Some(Duration::from_secs(1)),
            stuck: true,
            ..Timed::default()
        };
        let (flow, _) = before_sleep(&mut app, start, start + Duration::from_secs(5));
        assert_eq!(flow, ControlFlow::Wait);
    }
}
