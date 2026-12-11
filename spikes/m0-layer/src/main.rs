// M0 spike: wlr-layer-shell overlay on COSMIC.
// Modes:
//   top-input  — full-screen layer surface per output, accepts pointer, logs events
//   shield     — full-screen layer surface per output, empty input region (click-through)
//   passthrough— catcher (top layer, full input) + shield (top layer, empty input, on top)
// Logs JSONL pointer/keyboard events to the given path. Runs until killed.

use std::env;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use smithay_client_toolkit as sctk;
use sctk::delegate_registry;
use sctk::compositor::{CompositorHandler, CompositorState, Region};
use sctk::output::{OutputHandler, OutputState};
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::seat::keyboard::KeyboardHandler;
use sctk::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use sctk::seat::{Capability, SeatHandler, SeatState};
use sctk::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use sctk::shell::WaylandSurface;
use sctk::shm::slot::SlotPool;
use sctk::shm::{Shm, ShmHandler};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

struct Log {
    file: File,
}

impl Log {
    fn new(path: &str) -> Self {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open log");
        Log { file }
    }

    fn line(&mut self, s: &str) {
        let _ = writeln!(self.file, "{s}");
        let _ = self.file.flush();
    }
}

struct Vis {
    role: String,
    output_name: String,
    output_pos: (i32, i32),
    output_size: (i32, i32),
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    color: u32,
}

struct App {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    vis: Vec<Vis>,
    log: Log,
}

fn output_geometry(infos: &OutputState, output: &wl_output::WlOutput) -> ((i32, i32), (i32, i32), String) {
    if let Some(info) = infos.info(output) {
        let pos = info.logical_position.unwrap_or((0, 0));
        let size = info.logical_size.unwrap_or((1920, 1080));
        let name = info
            .name
            .clone()
            .unwrap_or_else(|| format!("output-{}", info.id));
        (pos, size, name)
    } else {
        ((0, 0), (1920, 1080), "unknown".into())
    }
}

impl App {
    fn create_vis(
        &mut self,
        compositor: &CompositorState,
        layer_shell: &LayerShell,
        qh: &QueueHandle<Self>,
        output: &wl_output::WlOutput,
        role: &str,
        color: u32,
        empty_input: bool,
    ) {
        let (pos, size, name) = output_geometry(&self.output_state, output);
        let surface = compositor.create_surface(qh);
        let layer = layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Top,
            Some("dendro-m0"),
            Some(output),
        );
        layer.set_anchor(Anchor::all());
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_size(0, 0);
        if empty_input {
            let region = Region::new(compositor).expect("region");
            layer.wl_surface().set_input_region(Some(region.wl_region()));
        }
        layer.commit();

        let pool = SlotPool::new(1920 * 1080 * 4, &self.shm).expect("pool");
        println!(
            "surface role={role} output={name} pos={pos:?} size={size:?} color=#{color:06x} empty_input={empty_input}"
        );
        self.log.line(&format!(
            "{{\"ts_ms\":{},\"ev\":\"surface_created\",\"role\":\"{role}\",\"output\":\"{name}\",\"x\":{},\"y\":{}}}",
            now_ms(),
            pos.0,
            pos.1
        ));
        self.vis.push(Vis {
            role: role.to_string(),
            output_name: name,
            output_pos: pos,
            output_size: size,
            layer,
            pool,
            width: 0,
            height: 0,
            color,
        });
    }

    fn draw(&mut self, idx: usize) {
        let vis = &mut self.vis[idx];
        let width = vis.width;
        let height = vis.height;
        if width == 0 || height == 0 {
            return;
        }
        let stride = width as i32 * 4;
        let (buffer, canvas) = match vis
            .pool
            .create_buffer(width as i32, height as i32, stride, wl_shm::Format::Argb8888)
        {
            Ok(v) => v,
            Err(e) => {
                eprintln!("create_buffer failed: {e:?}");
                return;
            }
        };
        let px = 0xFF00_0000u32 | vis.color;
        for chunk in canvas.chunks_exact_mut(4) {
            chunk.copy_from_slice(&px.to_le_bytes());
        }
        // 2px white border for visual bounds.
        for y in 0..height {
            for x in 0..width {
                let border = x < 2 || y < 2 || x + 2 >= width || y + 2 >= height;
                if border {
                    let i = ((y * width + x) * 4) as usize;
                    canvas[i..i + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                }
            }
        }
        vis.layer
            .wl_surface()
            .damage_buffer(0, 0, width as i32, height as i32);
        buffer.attach_to(vis.layer.wl_surface()).expect("attach");
        vis.layer.commit();
    }

    fn role_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<(String, String, (i32, i32))> {
        self.vis.iter().find_map(|v| {
            if v.layer.wl_surface().id() == surface.id() {
                Some((v.role.clone(), v.output_name.clone(), v.output_pos))
            } else {
                None
            }
        })
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        let role = self
            .vis
            .iter()
            .find(|v| v.layer.wl_surface().id() == layer.wl_surface().id())
            .map(|v| v.role.clone())
            .unwrap_or_default();
        println!("layer closed: {role}");
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let Some(idx) = self
            .vis
            .iter()
            .position(|v| v.layer.wl_surface().id() == layer.wl_surface().id())
        else {
            return;
        };
        let (w, h) = configure.new_size;
        let vis = &mut self.vis[idx];
        let w = if w == 0 { vis.output_size.0 as u32 } else { w };
        let h = if h == 0 { vis.output_size.1 as u32 } else { h };
        vis.width = w;
        vis.height = h;
        println!(
            "configure role={} output={} logical={}x{}",
            vis.role, vis.output_name, w, h
        );
        self.draw(idx);
        let _ = qh;
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
            println!("pointer capability acquired");
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
            println!("keyboard capability acquired");
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        _: Capability,
    ) {
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let Some((role, output, opos)) = self.role_for_surface(&ev.surface) else {
                continue;
            };
            let (kind, button) = match ev.kind {
                PointerEventKind::Enter { .. } => ("enter", 0),
                PointerEventKind::Leave { .. } => ("leave", 0),
                PointerEventKind::Motion { .. } => ("motion", 0),
                PointerEventKind::Press { button, .. } => ("press", button),
                PointerEventKind::Release { button, .. } => ("release", button),
                PointerEventKind::Axis { .. } => ("axis", 0),
            };
            let gx = opos.0 as f64 + ev.position.0;
            let gy = opos.1 as f64 + ev.position.1;
            self.log.line(&format!(
                "{{\"ts_ms\":{},\"ev\":\"pointer\",\"kind\":\"{kind}\",\"role\":\"{role}\",\"output\":\"{output}\",\"lx\":{:.2},\"ly\":{:.2},\"gx\":{:.2},\"gy\":{:.2},\"button\":{button}}}",
                now_ms(),
                ev.position.0,
                ev.position.1,
                gx,
                gy
            ));
        }
    }
}

impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[sctk::seat::keyboard::Keysym],
    ) {
        if let Some((role, output, _)) = self.role_for_surface(surface) {
            self.log.line(&format!(
                "{{\"ts_ms\":{},\"ev\":\"kbd_enter\",\"role\":\"{role}\",\"output\":\"{output}\"}}",
                now_ms()
            ));
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if let Some((role, output, _)) = self.role_for_surface(surface) {
            self.log.line(&format!(
                "{{\"ts_ms\":{},\"ev\":\"kbd_leave\",\"role\":\"{role}\",\"output\":\"{output}\"}}",
                now_ms()
            ));
        }
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: sctk::seat::keyboard::KeyEvent,
    ) {
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: sctk::seat::keyboard::KeyEvent,
    ) {
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: sctk::seat::keyboard::KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: sctk::seat::keyboard::Modifiers,
        _: sctk::seat::keyboard::RawModifiers,
        _: u32,
    ) {
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    sctk::registry_handlers![OutputState, SeatState];
}


fn main() {
    let mut args = env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "shield".into());
    let log_path = args.next().unwrap_or_else(|| "spikes/out/layer-events.jsonl".into());

    let conn = Connection::connect_to_env().expect("wayland connect");
    let (globals, mut queue) = registry_queue_init(&conn).expect("registry");
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("zwlr_layer_shell_v1");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pointer: None,
        keyboard: None,
        vis: Vec::new(),
        log: Log::new(&log_path),
    };

    let mut outputs: Vec<_> = Vec::new();
    for attempt in 0..6 {
        queue.roundtrip(&mut app).expect("roundtrip");
        outputs = app.output_state.outputs().collect();
        println!("roundtrip {attempt}: outputs={}", outputs.len());
        if outputs.len() >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    println!("mode={mode} outputs={}", outputs.len());
    for (i, output) in outputs.iter().enumerate() {
        let palette = [0x00_00C8_00u32, 0x00_00_00_C8u32, 0x00_C8_00_00u32, 0x00_C8_C8_00u32];
        let color = palette[i % palette.len()];
        match mode.as_str() {
            "top-input" => app.create_vis(&compositor, &layer_shell, &qh, output, "input", color, false),
            "shield" => app.create_vis(&compositor, &layer_shell, &qh, output, "shield", 0x0000_C8, true),
            "passthrough" => {
                app.create_vis(&compositor, &layer_shell, &qh, output, "catcher", 0x0030_3030, false);
                app.create_vis(&compositor, &layer_shell, &qh, output, "shield", 0x0000_C8, true);
            }
            other => panic!("unknown mode {other}"),
        }
    }

    loop {
        if let Err(e) = queue.blocking_dispatch(&mut app) {
            eprintln!("dispatch error: {e}");
            break;
        }
    }
}
