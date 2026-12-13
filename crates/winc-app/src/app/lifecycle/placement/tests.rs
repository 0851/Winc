//! `placement` 的测试：显示器变化以后窗口的大小和位置，以及新窗口的层叠位置。

use super::*;

const MAIN: Screen = Screen {
    x: 0.0,
    y: 0.0,
    width: 3840.0,
    height: 2160.0,
    scale: 2.0,
    work: None,
};

const LEFT: Screen = Screen {
    x: -1920.0,
    y: 0.0,
    width: 1920.0,
    height: 1080.0,
    scale: 1.0,
    work: None,
};

fn frame(position: Option<(f64, f64)>, width: f64, height: f64, scale: f64) -> WindowFrame {
    WindowFrame {
        position,
        width,
        height,
        scale,
        maximized: false,
    }
}

/// 回归 #95：从已最小化的窗口打开新窗口时，Windows 报告的位置为 (-32000, -32000)，错开后的位置
/// 不在任何显示器上，校验时不予采用，由系统决定。
#[test]
fn a_window_cascaded_from_a_minimized_one_is_not_placed_off_screen() {
    let at = cascaded((-32000.0, -32000.0), 2.0);
    assert_eq!(at, (-31944.0, -31944.0));
    let placed = place(&frame(Some(at), 1280.0, 820.0, 2.0), &[MAIN, LEFT]);
    assert_eq!(placed.position, None);
    assert_eq!((placed.width, placed.height), (1280.0, 820.0));
}

#[cfg(windows)]
#[test]
#[ignore = "creates a temporary window; requires an interactive Windows desktop"]
fn maximizing_immediately_after_a_move_keeps_the_new_normal_frame() {
    use std::sync::Arc;

    use winit::application::ApplicationHandler;
    use winit::event::WindowEvent;
    use winit::event_loop::EventLoop;
    use winit::platform::windows::EventLoopBuilderExtWindows;
    use winit::window::{Window, WindowId};

    struct TestApp(bool);
    impl ApplicationHandler for TestApp {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let window = Arc::new(
                event_loop
                    .create_window(
                        Window::default_attributes()
                            .with_decorations(false)
                            .with_visible(false)
                            .with_inner_size(winit::dpi::LogicalSize::new(720.0, 480.0)),
                    )
                    .unwrap(),
            );
            let mut app = App::for_test(Default::default(), Default::default());
            app.window.handle = Some(Arc::clone(&window));
            assert!(crate::windows::show_cloaked(&window, false));
            app.note_window_frame();
            let before = app.window.frame.unwrap();
            let (x, y) = before.position.unwrap();
            window.set_outer_position(PhysicalPosition::new(x + 40.0, y + 30.0));
            let pos = window.outer_position().unwrap();
            let moved = (f64::from(pos.x), f64::from(pos.y));
            assert_ne!(moved, (x, y));

            app.window_frame_changed();
            window.set_maximized(true);
            let saved = app.window_frame_now().unwrap();
            assert!(saved.maximized);
            assert_eq!(saved.position, Some(moved));

            self.0 = true;
            event_loop.exit();
        }

        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }

    let event_loop = EventLoop::builder().with_any_thread(true).build().unwrap();
    let mut app = TestApp(false);
    event_loop.run_app(&mut app).unwrap();
    assert!(app.0);
}
