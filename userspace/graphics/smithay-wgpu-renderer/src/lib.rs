//! A Smithay renderer over wgpu.
//!
//! [`WgpuRenderer`] implements Smithay 0.7's `Renderer`, `ImportMem`,
//! `ImportMemWl` and `Bind<wgpu::Texture>`, so a compositor's ordinary render
//! path (`render_elements_from_surface_tree`, `OutputDamageTracker`) draws
//! Wayland surface trees into a wgpu texture — on Akuma, the surface texture of
//! akuma-cli-wgpu's CPU backend, which `present` copies to `/dev/fb0`.
//!
//! It is device-agnostic: it takes a `wgpu::Device`/`Queue` and knows nothing of
//! the backend behind them.
//!
//! What it draws:
//!
//! * `wl_shm` buffers in `ARGB8888`/`XRGB8888` (the two every client must be
//!   able to use), imported into one cached texture per surface and updated
//!   only where the client reported damage.
//! * A 1:1, untransformed, fully opaque draw whose texture format matches the
//!   target is a `copy_texture_to_texture` per damage rect — the common case of
//!   a browser's window, and no shader runs for it.
//! * Everything else is a textured quad per element, clipped to each damage
//!   rect with a scissor, through one WGSL program with premultiplied-alpha
//!   "over" blending (`clear` uses the same program with blending off).
//!
//! Not supported (refused or ignored, never faked): dmabuf (`import_dmabuf`
//! errors, so a compositor must not advertise `zwp_linux_dmabuf_v1`), output
//! and buffer transforms other than `Normal` (drawn untransformed, logged
//! once), and the `TINT` debug flag.

use std::fmt;
use std::sync::{Arc, Mutex};

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{
    Bind, Color32F, ContextId, DebugFlags, Frame, ImportDma, ImportDmaWl, ImportMem,
    ImportMemWl, Renderer, RendererSuper, Texture, TextureFilter,
};
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_shm};
use smithay::utils::{Buffer as BufferCoord, Physical, Rectangle, Size, Transform};
use smithay::wayland::compositor::SurfaceData;
use smithay::wayland::shm;

/// The texture format both supported shm formats land in (little-endian
/// `ARGB8888` is B, G, R, A in memory).
pub const TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

const SHADER: &str = r#"
struct VOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
    @location(1) color: vec4f,
    @location(2) opaque: f32,
}

@vertex
fn vs(@location(0) p: vec2f, @location(1) t: vec4f, @location(2) c: vec4f) -> VOut {
    var o: VOut;
    o.pos = vec4f(p, 0.0, 1.0);
    o.uv = t.xy;
    o.color = c;
    o.opaque = t.z;
    return o;
}

@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;

@fragment
fn fs(i: VOut) -> @location(0) vec4f {
    let s = textureSample(tex, smp, i.uv);
    let a = select(s.a, 1.0, i.opaque > 0.5);
    return vec4f(s.rgb, a) * i.color;
}
"#;

/// position (clip space), uv + opaque flag, premultiplied color multiplier
#[derive(Clone, Copy)]
#[repr(C)]
struct Vertex {
    pos: [f32; 2],
    tex: [f32; 4],
    color: [f32; 4],
}
const VERTEX_BYTES: usize = std::mem::size_of::<Vertex>();

#[derive(Debug)]
pub enum WgpuError {
    /// A shm format other than ARGB8888/XRGB8888.
    UnsupportedFormat(wl_shm::Format),
    /// The client's buffer could not be read.
    Shm(shm::BufferAccessError),
    /// The buffer is smaller than its declared geometry.
    IncompleteBuffer,
    /// Something this renderer does not do (dmabuf).
    Unsupported(&'static str),
}

impl fmt::Display for WgpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WgpuError::UnsupportedFormat(format) => write!(f, "unsupported shm format {format:?}"),
            WgpuError::Shm(err) => write!(f, "shm buffer: {err}"),
            WgpuError::IncompleteBuffer => f.write_str("shm buffer smaller than its geometry"),
            WgpuError::Unsupported(what) => write!(f, "unsupported: {what}"),
        }
    }
}

impl std::error::Error for WgpuError {}

/// An imported texture: the wgpu texture and the bind group that samples it.
#[derive(Clone)]
pub struct WgpuTexture(Arc<TexInner>);

struct TexInner {
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
    width: u32,
    height: u32,
    fourcc: Fourcc,
    /// The format has no alpha channel (XRGB): sample alpha as 1.
    opaque: bool,
}

impl fmt::Debug for WgpuTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WgpuTexture")
            .field("size", &(self.0.width, self.0.height))
            .field("format", &self.0.fourcc)
            .finish()
    }
}

impl Texture for WgpuTexture {
    fn width(&self) -> u32 {
        self.0.width
    }
    fn height(&self) -> u32 {
        self.0.height
    }
    fn format(&self) -> Option<Fourcc> {
        Some(self.0.fourcc)
    }
}

/// A bound render target: a wgpu texture with `RENDER_ATTACHMENT | COPY_DST`
/// usage in [`TEXTURE_FORMAT`].
pub struct WgpuTarget<'a> {
    texture: &'a wgpu::Texture,
    view: wgpu::TextureView,
}

impl fmt::Debug for WgpuTarget<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WgpuTarget")
            .field("size", &(self.texture.width(), self.texture.height()))
            .finish()
    }
}

impl Texture for WgpuTarget<'_> {
    fn width(&self) -> u32 {
        self.texture.width()
    }
    fn height(&self) -> u32 {
        self.texture.height()
    }
    fn format(&self) -> Option<Fourcc> {
        Some(Fourcc::Argb8888)
    }
}

pub struct WgpuRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    id: ContextId<WgpuTexture>,
    bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    over: wgpu::RenderPipeline,
    replace: wgpu::RenderPipeline,
    /// 1x1 white, for solid fills through the texture program
    white: WgpuTexture,
    debug: DebugFlags,
    warned_transform: bool,
}

impl fmt::Debug for WgpuRenderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WgpuRenderer").finish_non_exhaustive()
    }
}

impl WgpuRenderer {
    /// Build the renderer's pipelines on `device`. Targets must be
    /// [`TEXTURE_FORMAT`].
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> WgpuRenderer {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("smithay-wgpu"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("smithay-wgpu texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("smithay-wgpu"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let attributes = [
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 8, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 24, shader_location: 2 },
        ];
        let pipeline = |blend: Option<wgpu::BlendState>, label| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: VERTEX_BYTES as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &attributes,
                    })],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: TEXTURE_FORMAT,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let over = pipeline(Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), "smithay-wgpu over");
        let replace = pipeline(None, "smithay-wgpu replace");
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("smithay-wgpu nearest"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let white = make_texture(&device, &bgl, &sampler, 1, 1, Fourcc::Argb8888);
        let renderer = WgpuRenderer {
            device,
            queue,
            id: ContextId::new(),
            bgl,
            sampler,
            over,
            replace,
            white,
            debug: DebugFlags::empty(),
            warned_transform: false,
        };
        renderer.write(&renderer.white, &[255; 4], 0, 4, Rectangle::from_size((1, 1).into()));
        renderer
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    fn create_texture(&self, width: u32, height: u32, fourcc: Fourcc) -> WgpuTexture {
        make_texture(&self.device, &self.bgl, &self.sampler, width, height, fourcc)
    }

    /// Copy `region` of a client buffer (`data`, rows `stride` bytes apart,
    /// pixel (0,0) at `offset`) into the same region of `texture`.
    fn write(&self, texture: &WgpuTexture, data: &[u8], offset: usize, stride: usize, region: Rectangle<i32, BufferCoord>) {
        let Some(region) = region.intersection(Rectangle::from_size((texture.0.width as i32, texture.0.height as i32).into()))
        else {
            return;
        };
        if region.is_empty() {
            return;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture.0.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: region.loc.x as u32, y: region.loc.y as u32, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: (offset + region.loc.y as usize * stride + region.loc.x as usize * 4) as u64,
                bytes_per_row: Some(stride as u32),
                rows_per_image: None,
            },
            wgpu::Extent3d { width: region.size.w as u32, height: region.size.h as u32, depth_or_array_layers: 1 },
        );
    }
}

fn make_texture(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    fourcc: Fourcc,
) -> WgpuTexture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("smithay-wgpu surface"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TEXTURE_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("smithay-wgpu surface"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    });
    WgpuTexture(Arc::new(TexInner {
        texture,
        bind,
        width,
        height,
        fourcc,
        opaque: matches!(fourcc, Fourcc::Xrgb8888),
    }))
}

fn fourcc_of(format: wl_shm::Format) -> Option<Fourcc> {
    match format {
        wl_shm::Format::Argb8888 => Some(Fourcc::Argb8888),
        wl_shm::Format::Xrgb8888 => Some(Fourcc::Xrgb8888),
        _ => None,
    }
}

/// The texture cached per surface, so a client's every commit updates one
/// texture instead of allocating a new one.
#[derive(Default)]
struct ShmCache(Mutex<Option<(ContextId<WgpuTexture>, WgpuTexture)>>);

impl RendererSuper for WgpuRenderer {
    type Error = WgpuError;
    type TextureId = WgpuTexture;
    type Framebuffer<'buffer> = WgpuTarget<'buffer>;
    type Frame<'frame, 'buffer>
        = WgpuFrame<'frame, 'buffer>
    where
        'buffer: 'frame,
        Self: 'frame;
}

impl Renderer for WgpuRenderer {
    fn context_id(&self) -> ContextId<WgpuTexture> {
        self.id.clone()
    }
    fn downscale_filter(&mut self, _filter: TextureFilter) -> Result<(), WgpuError> {
        Ok(())
    }
    fn upscale_filter(&mut self, _filter: TextureFilter) -> Result<(), WgpuError> {
        Ok(())
    }
    fn set_debug_flags(&mut self, flags: DebugFlags) {
        self.debug = flags;
    }
    fn debug_flags(&self) -> DebugFlags {
        self.debug
    }
    fn render<'frame, 'buffer>(
        &'frame mut self,
        framebuffer: &'frame mut WgpuTarget<'buffer>,
        output_size: Size<i32, Physical>,
        dst_transform: Transform,
    ) -> Result<WgpuFrame<'frame, 'buffer>, WgpuError>
    where
        'buffer: 'frame,
    {
        if dst_transform != Transform::Normal && !self.warned_transform {
            tracing::warn!(?dst_transform, "output transforms are not supported; drawing untransformed");
            self.warned_transform = true;
        }
        Ok(WgpuFrame {
            renderer: self,
            target: framebuffer,
            size: output_size,
            transform: dst_transform,
            ops: Vec::new(),
            verts: Vec::new(),
            finished: false,
        })
    }
    fn wait(&mut self, _sync: &SyncPoint) -> Result<(), WgpuError> {
        Ok(())
    }
}

impl Bind<wgpu::Texture> for WgpuRenderer {
    fn bind<'a>(&mut self, target: &'a mut wgpu::Texture) -> Result<WgpuTarget<'a>, WgpuError> {
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        Ok(WgpuTarget { texture: target, view })
    }
}

impl ImportMem for WgpuRenderer {
    fn import_memory(
        &mut self,
        data: &[u8],
        format: Fourcc,
        size: Size<i32, BufferCoord>,
        _flipped: bool,
    ) -> Result<WgpuTexture, WgpuError> {
        if !matches!(format, Fourcc::Argb8888 | Fourcc::Xrgb8888) {
            return Err(WgpuError::Unsupported("memory format other than ARGB/XRGB8888"));
        }
        if data.len() < size.w as usize * size.h as usize * 4 {
            return Err(WgpuError::IncompleteBuffer);
        }
        let texture = self.create_texture(size.w as u32, size.h as u32, format);
        self.write(&texture, data, 0, size.w as usize * 4, Rectangle::from_size(size));
        Ok(texture)
    }

    fn update_memory(
        &mut self,
        texture: &WgpuTexture,
        data: &[u8],
        region: Rectangle<i32, BufferCoord>,
    ) -> Result<(), WgpuError> {
        // `data` is the whole image, as for import_memory
        self.write(texture, data, 0, texture.0.width as usize * 4, region);
        Ok(())
    }

    fn mem_formats(&self) -> Box<dyn Iterator<Item = Fourcc>> {
        Box::new([Fourcc::Argb8888, Fourcc::Xrgb8888].into_iter())
    }
}

impl ImportMemWl for WgpuRenderer {
    fn import_shm_buffer(
        &mut self,
        buffer: &wl_buffer::WlBuffer,
        surface: Option<&SurfaceData>,
        damage: &[Rectangle<i32, BufferCoord>],
    ) -> Result<WgpuTexture, WgpuError> {
        let cache = surface.map(|s| {
            s.data_map.insert_if_missing_threadsafe(ShmCache::default);
            s.data_map.get::<ShmCache>().unwrap()
        });
        shm::with_buffer_contents(buffer, |ptr, len, data| {
            let fourcc = fourcc_of(data.format).ok_or(WgpuError::UnsupportedFormat(data.format))?;
            let (w, h, stride, offset) = (data.width, data.height, data.stride, data.offset);
            if w <= 0 || h <= 0 || stride < w * 4 || offset < 0 {
                return Err(WgpuError::IncompleteBuffer);
            }
            let needed = offset as usize + stride as usize * (h as usize - 1) + w as usize * 4;
            if len < needed {
                return Err(WgpuError::IncompleteBuffer);
            }
            // SAFETY: smithay keeps the pool mapped for the duration of the
            // closure and `len` is the mapping's length; we only read.
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };

            let reuse = cache.and_then(|c| {
                c.0.lock().unwrap().as_ref().and_then(|(id, tex)| {
                    (*id == self.id && tex.0.width == w as u32 && tex.0.height == h as u32 && tex.0.fourcc == fourcc)
                        .then(|| tex.clone())
                })
            });
            let full = Rectangle::from_size((w, h).into());
            let texture = match reuse {
                Some(texture) => {
                    if damage.is_empty() {
                        stats::add(&stats::IMPORT_PX, w, h);
                        self.write(&texture, bytes, offset as usize, stride as usize, full);
                    }
                    for rect in damage {
                        stats::add(&stats::IMPORT_PX, rect.size.w, rect.size.h);
                        self.write(&texture, bytes, offset as usize, stride as usize, *rect);
                    }
                    texture
                }
                None => {
                    let texture = self.create_texture(w as u32, h as u32, fourcc);
                    stats::add(&stats::IMPORT_PX, w, h);
                    self.write(&texture, bytes, offset as usize, stride as usize, full);
                    if let Some(c) = cache {
                        *c.0.lock().unwrap() = Some((self.id.clone(), texture.clone()));
                    }
                    texture
                }
            };
            Ok(texture)
        })
        .map_err(WgpuError::Shm)?
    }
}

impl ImportDma for WgpuRenderer {
    fn import_dmabuf(
        &mut self,
        _dmabuf: &Dmabuf,
        _damage: Option<&[Rectangle<i32, BufferCoord>]>,
    ) -> Result<WgpuTexture, WgpuError> {
        Err(WgpuError::Unsupported("dmabuf"))
    }
}

// Default method only; with ImportMemWl this gives smithay's blanket ImportAll.
impl ImportDmaWl for WgpuRenderer {}

/// Pixel counters a compositor can sample (`stats::take`): what each frame cost.
pub mod stats {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Client-buffer pixels copied into textures (`import_shm_buffer`).
    pub static IMPORT_PX: AtomicU64 = AtomicU64::new(0);
    /// Pixels drawn as plain copies (opaque, 1:1).
    pub static COPY_PX: AtomicU64 = AtomicU64::new(0);
    /// Pixels drawn through the blended software quad path.
    pub static BLEND_PX: AtomicU64 = AtomicU64::new(0);

    /// `(import, copy, blend)` since the last call.
    pub fn take() -> (u64, u64, u64) {
        (IMPORT_PX.swap(0, Ordering::Relaxed), COPY_PX.swap(0, Ordering::Relaxed), BLEND_PX.swap(0, Ordering::Relaxed))
    }

    pub(crate) fn add(c: &AtomicU64, w: i32, h: i32) {
        c.fetch_add((w.max(0) as u64) * (h.max(0) as u64), Ordering::Relaxed);
    }
}

enum Op {
    Copy {
        texture: WgpuTexture,
        src: (u32, u32),
        dst: (u32, u32),
        size: (u32, u32),
    },
    Quad {
        texture: WgpuTexture,
        replace: bool,
        first: u32,
        /// x, y, w, h in target pixels
        scissors: Vec<[u32; 4]>,
    },
}

pub struct WgpuFrame<'frame, 'buffer> {
    renderer: &'frame mut WgpuRenderer,
    target: &'frame mut WgpuTarget<'buffer>,
    size: Size<i32, Physical>,
    transform: Transform,
    ops: Vec<Op>,
    verts: Vec<Vertex>,
    finished: bool,
}

impl fmt::Debug for WgpuFrame<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WgpuFrame").field("size", &self.size).field("ops", &self.ops.len()).finish()
    }
}

impl WgpuFrame<'_, '_> {
    fn bounds(&self) -> Rectangle<i32, Physical> {
        let (tw, th) = (self.target.texture.width() as i32, self.target.texture.height() as i32);
        Rectangle::from_size((self.size.w.min(tw), self.size.h.min(th)).into())
    }

    /// `damage` (relative to `dst`) made absolute and clipped to `dst` and the target.
    fn clip(&self, dst: Rectangle<i32, Physical>, damage: &[Rectangle<i32, Physical>]) -> Vec<Rectangle<i32, Physical>> {
        let bounds = self.bounds();
        damage
            .iter()
            .filter_map(|d| {
                let abs = Rectangle::new(d.loc + dst.loc, d.size);
                abs.intersection(dst)?.intersection(bounds)
            })
            .filter(|r| !r.is_empty())
            .collect()
    }

    /// One quad covering `dst`, sampling `uv` (normalized) of `texture`, drawn
    /// in each of `rects` (absolute, already clipped).
    fn quad(&mut self, texture: &WgpuTexture, dst: Rectangle<f64, Physical>, uv: [f32; 4], color: [f32; 4], replace: bool, rects: &[Rectangle<i32, Physical>]) {
        if rects.is_empty() {
            return;
        }
        let (tw, th) = (self.target.texture.width() as f64, self.target.texture.height() as f64);
        let x0 = (dst.loc.x / tw * 2.0 - 1.0) as f32;
        let x1 = ((dst.loc.x + dst.size.w) / tw * 2.0 - 1.0) as f32;
        let y0 = (1.0 - dst.loc.y / th * 2.0) as f32;
        let y1 = (1.0 - (dst.loc.y + dst.size.h) / th * 2.0) as f32;
        let opaque = if texture.0.opaque { 1.0 } else { 0.0 };
        let [u0, v0, u1, v1] = uv;
        let v = |x, y, u, w| Vertex { pos: [x, y], tex: [u, w, opaque, 0.0], color };
        let first = self.verts.len() as u32;
        self.verts.extend([
            v(x0, y0, u0, v0),
            v(x1, y0, u1, v0),
            v(x0, y1, u0, v1),
            v(x1, y0, u1, v0),
            v(x1, y1, u1, v1),
            v(x0, y1, u0, v1),
        ]);
        let scissors = rects
            .iter()
            .map(|r| [r.loc.x as u32, r.loc.y as u32, r.size.w as u32, r.size.h as u32])
            .collect();
        self.ops.push(Op::Quad { texture: texture.clone(), replace, first, scissors });
    }

    fn solid(&mut self, dst: Rectangle<i32, Physical>, rects: &[Rectangle<i32, Physical>], color: Color32F, replace: bool) {
        let white = self.renderer.white.clone();
        let c = color.components();
        self.quad(&white, dst.to_f64(), [0.0, 0.0, 1.0, 1.0], c, replace, rects);
    }

    fn flush(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.ops.is_empty() {
            return;
        }
        let r = &*self.renderer;
        let vbuf = (!self.verts.is_empty()).then(|| {
            let mut bytes = Vec::with_capacity(self.verts.len() * VERTEX_BYTES);
            for v in &self.verts {
                for f in v.pos.iter().chain(&v.tex).chain(&v.color) {
                    bytes.extend_from_slice(&f.to_le_bytes());
                }
            }
            let buf = r.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("smithay-wgpu quads"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            r.queue.write_buffer(&buf, 0, &bytes);
            buf
        });
        let mut enc = r.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("smithay-wgpu frame") });
        let mut i = 0;
        while i < self.ops.len() {
            match &self.ops[i] {
                Op::Copy { texture, src, dst, size } => {
                    enc.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &texture.0.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d { x: src.0, y: src.1, z: 0 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::TexelCopyTextureInfo {
                            texture: self.target.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d { x: dst.0, y: dst.1, z: 0 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    );
                    i += 1;
                }
                Op::Quad { .. } => {
                    // every consecutive quad goes into one pass
                    let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("smithay-wgpu quads"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &self.target.view,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                            depth_slice: None,
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass.set_vertex_buffer(0, vbuf.as_ref().expect("quads without vertices").slice(..));
                    while let Some(Op::Quad { texture, replace, first, scissors }) = self.ops.get(i) {
                        pass.set_pipeline(if *replace { &r.replace } else { &r.over });
                        pass.set_bind_group(0, &texture.0.bind, &[]);
                        for [x, y, w, h] in scissors {
                            pass.set_scissor_rect(*x, *y, *w, *h);
                            pass.draw(*first..*first + 6, 0..1);
                        }
                        i += 1;
                    }
                }
            }
        }
        let done = r.queue.submit([enc.finish()]);
        let _ = r.device.poll(wgpu::PollType::Wait { submission_index: Some(done), timeout: None });
    }
}

impl Frame for WgpuFrame<'_, '_> {
    type Error = WgpuError;
    type TextureId = WgpuTexture;

    fn context_id(&self) -> ContextId<WgpuTexture> {
        self.renderer.id.clone()
    }

    fn clear(&mut self, color: Color32F, at: &[Rectangle<i32, Physical>]) -> Result<(), WgpuError> {
        let all = self.bounds();
        let rects = self.clip(all, at);
        self.solid(all, &rects, color, true);
        Ok(())
    }

    fn draw_solid(
        &mut self,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        color: Color32F,
    ) -> Result<(), WgpuError> {
        let rects = self.clip(dst, damage);
        let replace = color.is_opaque();
        self.solid(dst, &rects, color, replace);
        Ok(())
    }

    fn render_texture_from_to(
        &mut self,
        texture: &WgpuTexture,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        src_transform: Transform,
        alpha: f32,
    ) -> Result<(), WgpuError> {
        if src_transform != Transform::Normal && !self.renderer.warned_transform {
            tracing::warn!(?src_transform, "buffer transforms are not supported; drawing untransformed");
            self.renderer.warned_transform = true;
        }
        let rects = self.clip(dst, damage);
        if rects.is_empty() {
            return Ok(());
        }
        // 1:1 integral placement: opaque parts are plain copies
        let one_to_one = src.loc.x.fract() == 0.0
            && src.loc.y.fract() == 0.0
            && src.size.w as i32 == dst.size.w
            && src.size.h as i32 == dst.size.h
            && src.size.w.fract() == 0.0
            && src.size.h.fract() == 0.0;
        let copyable = one_to_one && alpha >= 1.0 && self.transform == Transform::Normal;
        let mut blend = Vec::new();
        for rect in rects {
            let local = Rectangle::new(rect.loc - dst.loc, rect.size);
            let opaque = texture.0.opaque || opaque_regions.iter().any(|o| o.contains_rect(local));
            if copyable && opaque {
                stats::add(&stats::COPY_PX, rect.size.w, rect.size.h);
                self.ops.push(Op::Copy {
                    texture: texture.clone(),
                    src: ((src.loc.x as i32 + local.loc.x) as u32, (src.loc.y as i32 + local.loc.y) as u32),
                    dst: (rect.loc.x as u32, rect.loc.y as u32),
                    size: (rect.size.w as u32, rect.size.h as u32),
                });
            } else {
                stats::add(&stats::BLEND_PX, rect.size.w, rect.size.h);
                blend.push(rect);
            }
        }
        if !blend.is_empty() {
            let (tw, th) = (texture.0.width as f64, texture.0.height as f64);
            let uv = [
                (src.loc.x / tw) as f32,
                (src.loc.y / th) as f32,
                ((src.loc.x + src.size.w) / tw) as f32,
                ((src.loc.y + src.size.h) / th) as f32,
            ];
            self.quad(texture, dst.to_f64(), uv, [alpha; 4], false, &blend);
        }
        Ok(())
    }

    fn transformation(&self) -> Transform {
        self.transform
    }

    fn wait(&mut self, _sync: &SyncPoint) -> Result<(), WgpuError> {
        Ok(())
    }

    fn finish(mut self) -> Result<SyncPoint, WgpuError> {
        self.flush();
        Ok(SyncPoint::signaled())
    }
}

impl Drop for WgpuFrame<'_, '_> {
    fn drop(&mut self) {
        self.flush();
    }
}
