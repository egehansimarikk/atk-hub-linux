//! The glass OSD window: a `zwlr_layer_shell_v1` overlay surface with its own short-lived
//! Wayland connection. It is independent of the panel's window, so it works with the panel
//! hidden or minimized, and from the daemon, which has no window at all.
//!
//! The surface takes no keyboard focus and has an empty input region (clicks go through it).
//! Everything here lives only while a card is on screen.

use crate::render::{Painter, Scene, PAD, SURFACE_H, SURFACE_W};
use crate::Card;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{memfd_create, MemfdFlags};
use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

/// Gap between the card and the screen edges (logical px).
const MARGIN: i32 = 24;
/// A compositor that does not answer in this time does not get to hold back the fallback.
const CONFIGURE_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest wait between looks at the clock and at new cards. Only while a card is visible.
const TICK: Duration = Duration::from_millis(50);

/// Shows cards on the overlay. Keeps the font index between cards, nothing else.
#[derive(Default)]
pub struct Overlay {
    painter: Option<Painter>,
}

impl Overlay {
    /// Show `card` until its time is up; `next` is asked for newer cards, which replace it in
    /// place. `Err` means the card never made it to the screen (no layer-shell, no Wayland, …).
    pub fn show(&mut self, card: &Card, mut next: impl FnMut() -> Option<Card>) -> Result<(), String> {
        let conn = connect()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 =
            globals.bind(&qh, 1..=4, ()).map_err(|_| "the compositor has no zwlr_layer_shell_v1".to_string())?;
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=6, ()).map_err(|e| e.to_string())?;
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;

        let surface = compositor.create_surface(&qh, ());
        let layer = shell.get_layer_surface(&surface, None, zwlr_layer_shell_v1::Layer::Overlay, "atk-hub-osd".into(), &qh, ());
        layer.set_size(SURFACE_W, SURFACE_H);
        layer.set_anchor(zwlr_layer_surface_v1::Anchor::Bottom | zwlr_layer_surface_v1::Anchor::Right);
        let inset = MARGIN - PAD as i32; // the surface's own transparent border is part of the gap
        layer.set_margin(0, inset, inset, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
        let nothing = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&nothing));
        nothing.destroy();
        // fractional scaling needs both; otherwise wl_surface's integer scale is used
        let viewporter = globals.bind::<wp_viewporter::WpViewporter, _, _>(&qh, 1..=1, ());
        let fractional = globals.bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, ());
        let viewport = match (viewporter, fractional) {
            (Ok(v), Ok(f)) => {
                f.get_fractional_scale(&surface, &qh, ());
                let viewport = v.get_viewport(&surface, &qh, ());
                viewport.set_destination(SURFACE_W as i32, SURFACE_H as i32);
                Some(viewport)
            }
            _ => None,
        };
        surface.commit();

        let painter = self.painter.get_or_insert_with(Painter::new);
        let mut st = State { fractional: viewport.is_some(), scale: 1.0, configured: false, closed: false, frame_due: true };
        let asked = Instant::now();
        while !st.configured {
            if st.closed || asked.elapsed() > CONFIGURE_TIMEOUT {
                return Err("the compositor did not place the overlay".into());
            }
            wait(&conn, &mut queue, &mut st)?;
        }

        let mut card = card.clone();
        let mut scale = st.scale;
        let mut scene = Scene::new(card.kind, painter.card(&card, scale)?, scale);
        let mut buffers = Buffers::default();
        let mut since = Instant::now();
        loop {
            // only the newest matters
            if let Some(new) = std::iter::from_fn(&mut next).last() {
                if let Ok(pixels) = painter.card(&new, scale) {
                    scene.update(new.kind, pixels, since.elapsed());
                    since = Instant::now();
                    card = new;
                }
            }
            let t = since.elapsed();
            if st.closed || Scene::finished(t) {
                break;
            }
            if st.scale != scale {
                if let Ok(pixels) = painter.card(&card, st.scale) {
                    scene.rescale(pixels, st.scale);
                    buffers = Buffers::default();
                }
                scale = st.scale;
            }
            if st.frame_due {
                let frame = scene.frame(t);
                if let Some(buffer) = buffers.fill(&shm, &qh, &frame).map_err(|e| e.to_string())? {
                    if viewport.is_none() {
                        surface.set_buffer_scale(scale as i32);
                    }
                    surface.attach(Some(buffer), 0, 0);
                    surface.damage_buffer(0, 0, frame.width() as i32, frame.height() as i32);
                    surface.frame(&qh, ());
                    surface.commit();
                    st.frame_due = false;
                }
            }
            // once visible, losing the compositor ends the card; it must not show up twice
            if wait(&conn, &mut queue, &mut st).is_err() {
                return Ok(());
            }
        }
        layer.destroy();
        surface.destroy();
        let _ = conn.flush();
        Ok(())
    }
}

/// `$WAYLAND_DISPLAY`. The daemon may have been started by systemd before the desktop session
/// and so without that variable: then look for the session's socket.
fn connect() -> Result<Connection, String> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let dir = var("XDG_RUNTIME_DIR").map(PathBuf::from);
    let candidates: Vec<PathBuf> = match (var("WAYLAND_DISPLAY"), dir) {
        (Some(name), dir) => vec![dir.unwrap_or_default().join(name)], // an absolute name replaces dir
        (None, Some(dir)) if var("DISPLAY").is_none() => (0..10).map(|i| dir.join(format!("wayland-{i}"))).collect(),
        _ => return Err("not a Wayland session".into()),
    };
    let stream = candidates.iter().find_map(|p| UnixStream::connect(p).ok()).ok_or("no Wayland compositor")?;
    Connection::from_socket(stream).map_err(|e| e.to_string())
}

/// Send requests, sleep until the compositor says something or [`TICK`] is over, handle events.
fn wait(conn: &Connection, queue: &mut EventQueue<State>, st: &mut State) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| e.to_string();
    if queue.dispatch_pending(st).map_err(|e| err(&e))? > 0 {
        return Ok(());
    }
    conn.flush().map_err(|e| err(&e))?;
    let Some(guard) = queue.prepare_read() else { return Ok(()) };
    let timeout = Timespec { tv_sec: 0, tv_nsec: TICK.subsec_nanos().into() };
    let ready = match poll(&mut [PollFd::from_borrowed_fd(guard.connection_fd(), PollFlags::IN)], Some(&timeout)) {
        Ok(n) => n > 0,
        Err(rustix::io::Errno::INTR) => false,
        Err(e) => return Err(err(&e)),
    };
    if ready {
        match guard.read() {
            Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(err(&e)),
            Ok(_) => {}
        }
    }
    queue.dispatch_pending(st).map_err(|e| err(&e))?;
    Ok(())
}

struct State {
    /// the scale comes from wp_fractional_scale_v1, not from wl_surface
    fractional: bool,
    scale: f32,
    configured: bool,
    closed: bool,
    /// the compositor wants a new frame
    frame_due: bool,
}

/// Shared-memory frames the compositor may still be reading.
#[derive(Default)]
struct Buffers(Vec<Slot>);

struct Slot {
    memory: File,
    buffer: wl_buffer::WlBuffer,
    busy: Arc<AtomicBool>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

impl Buffers {
    /// Copy `frame` into a free buffer. `None`: all are in use, try again after the next event.
    fn fill(&mut self, shm: &wl_shm::WlShm, qh: &QueueHandle<State>, frame: &resvg::tiny_skia::Pixmap) -> std::io::Result<Option<&wl_buffer::WlBuffer>> {
        let i = match self.0.iter().position(|s| !s.busy.load(Relaxed)) {
            Some(i) => i,
            None if self.0.len() < 3 => {
                let (w, h) = (frame.width() as i32, frame.height() as i32);
                let memory = File::from(memfd_create("atk-hub-osd", MemfdFlags::CLOEXEC)?);
                memory.set_len(frame.data().len() as u64)?;
                let pool = shm.create_pool(memory.as_fd(), w * h * 4, qh, ());
                let busy = Arc::new(AtomicBool::new(false));
                let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, busy.clone());
                pool.destroy();
                self.0.push(Slot { memory, buffer, busy });
                self.0.len() - 1
            }
            None => return Ok(None),
        };
        // premultiplied RGBA -> ARGB8888, which is a native-endian 32-bit word
        let pixels: Vec<u8> =
            frame.data().as_chunks::<4>().0.iter().flat_map(|p| u32::from_be_bytes([p[3], p[0], p[1], p[2]]).to_ne_bytes()).collect();
        let slot = &self.0[i];
        slot.memory.write_all_at(&pixels, 0)?;
        slot.busy.store(true, Relaxed);
        Ok(Some(&slot.buffer))
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for State {
    fn event(st: &mut Self, layer: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ev: zwlr_layer_surface_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer.ack_configure(serial);
                st.configured = true;
            }
            zwlr_layer_surface_v1::Event::Closed => st.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for State {
    fn event(st: &mut Self, _: &wp_fractional_scale_v1::WpFractionalScaleV1, ev: wp_fractional_scale_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            st.scale = (scale as f32 / 120.0).clamp(0.5, 8.0);
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(st: &mut Self, _: &wl_surface::WlSurface, ev: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let (false, wl_surface::Event::PreferredBufferScale { factor }) = (st.fractional, ev) {
            st.scale = factor.clamp(1, 8) as f32;
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(st: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        st.frame_due = true;
    }
}

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> for State {
    fn event(_: &mut Self, _: &wl_buffer::WlBuffer, ev: wl_buffer::Event, busy: &Arc<AtomicBool>, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = ev {
            busy.store(false, Relaxed);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(State: wl_compositor::WlCompositor);
delegate_noop!(State: wl_region::WlRegion);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(State: wp_viewporter::WpViewporter);
delegate_noop!(State: wp_viewport::WpViewport);
delegate_noop!(State: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
