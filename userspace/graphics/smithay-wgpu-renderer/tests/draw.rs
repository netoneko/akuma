//! The renderer drawn through akuma-cli-wgpu's CPU backend and read back.

use akuma_cli_wgpu::wgpu_backend::backend;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::{Bind, Color32F, Frame, ImportMem, Renderer};
use smithay::utils::{Physical, Rectangle, Size, Transform};
use smithay_wgpu_renderer::{WgpuRenderer, TEXTURE_FORMAT};

const W: u32 = 8;
const H: u32 = 8;

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut f = std::pin::pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

fn setup() -> (WgpuRenderer, wgpu::Texture) {
    let instance = wgpu::Instance::from_custom(backend::Instance);
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TEXTURE_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    (WgpuRenderer::new(device, queue), target)
}

/// The target's pixels as B, G, R, A.
fn read(r: &WgpuRenderer, target: &wgpu::Texture) -> Vec<[u8; 4]> {
    let pitch = 256u32;
    let buf = r.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (pitch * H) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = r.device().create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: target, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch), rows_per_image: None },
        },
        wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    r.queue().submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    let _ = r.device().poll(wgpu::PollType::wait_indefinitely());
    let data = buf.slice(..).get_mapped_range().unwrap();
    let mut out = Vec::new();
    for y in 0..H as usize {
        for x in 0..W as usize {
            let o = y * pitch as usize + x * 4;
            out.push([data[o], data[o + 1], data[o + 2], data[o + 3]]);
        }
    }
    out
}

fn px(img: &[[u8; 4]], x: usize, y: usize) -> [u8; 4] {
    img[y * W as usize + x]
}

fn full() -> Rectangle<i32, Physical> {
    Rectangle::from_size((W as i32, H as i32).into())
}

fn size() -> Size<i32, Physical> {
    (W as i32, H as i32).into()
}

/// A solid `w`x`h` image in memory order B, G, R, A.
fn image(w: usize, h: usize, bgra: [u8; 4]) -> Vec<u8> {
    bgra.iter().copied().cycle().take(w * h * 4).collect()
}

#[test]
fn clear_fills_only_the_given_rects() {
    let (mut r, mut target) = setup();
    {
        let mut fb = r.bind(&mut target).unwrap();
        let mut frame = r.render(&mut fb, size(), Transform::Normal).unwrap();
        frame.clear(Color32F::new(0.0, 0.0, 1.0, 1.0), &[full()]).unwrap();
        frame.clear(Color32F::new(1.0, 0.0, 0.0, 1.0), &[Rectangle::new((2, 2).into(), (2, 3).into())]).unwrap();
        let _ = frame.finish().unwrap();
    }
    let img = read(&r, &target);
    assert_eq!(px(&img, 0, 0), [255, 0, 0, 255], "blue everywhere else");
    assert_eq!(px(&img, 2, 2), [0, 0, 255, 255], "red inside");
    assert_eq!(px(&img, 3, 4), [0, 0, 255, 255], "red to the rect's last pixel");
    assert_eq!(px(&img, 4, 2), [255, 0, 0, 255], "not past its right edge");
    assert_eq!(px(&img, 2, 5), [255, 0, 0, 255], "not past its bottom edge");
}

#[test]
fn an_opaque_texture_lands_one_to_one_and_damage_clips_it() {
    let (mut r, mut target) = setup();
    // a 4x4 XRGB texture with a garbage alpha byte: it must not matter
    let mut data = image(4, 4, [10, 20, 30, 0]);
    data[(1 * 4 + 2) * 4] = 99; // pixel (2,1)
    let tex = r.import_memory(&data, Fourcc::Xrgb8888, (4, 4).into(), false).unwrap();
    {
        let mut fb = r.bind(&mut target).unwrap();
        let mut frame = r.render(&mut fb, size(), Transform::Normal).unwrap();
        frame.clear(Color32F::new(0.0, 0.0, 0.0, 1.0), &[full()]).unwrap();
        let dst = Rectangle::new((2, 2).into(), (4, 4).into());
        // damage is relative to dst: only its left half
        let damage = [Rectangle::from_size((2, 4).into())];
        frame
            .render_texture_from_to(&tex, Rectangle::from_size((4, 4).into()).to_f64(), dst, &damage, &[], Transform::Normal, 1.0)
            .unwrap();
        let _ = frame.finish().unwrap();
    }
    let img = read(&r, &target);
    assert_eq!(&px(&img, 2, 2)[..3], &[10, 20, 30], "drawn at dst");
    assert_eq!(&px(&img, 3, 5)[..3], &[10, 20, 30]);
    assert_eq!(&px(&img, 4, 3)[..3], &[0, 0, 0], "outside the damage: untouched");
    assert_eq!(&px(&img, 1, 2)[..3], &[0, 0, 0], "outside dst: untouched");
}

#[test]
fn a_translucent_texture_blends_premultiplied_over_the_target() {
    let (mut r, mut target) = setup();
    // premultiplied 50% red: (B,G,R,A) = (0,0,128,128)
    let tex = r.import_memory(&image(8, 8, [0, 0, 128, 128]), Fourcc::Argb8888, (8, 8).into(), false).unwrap();
    {
        let mut fb = r.bind(&mut target).unwrap();
        let mut frame = r.render(&mut fb, size(), Transform::Normal).unwrap();
        frame.clear(Color32F::new(0.0, 0.0, 1.0, 1.0), &[full()]).unwrap();
        frame
            .render_texture_from_to(&tex, Rectangle::from_size((8.0, 8.0).into()), full(), &[full()], &[], Transform::Normal, 1.0)
            .unwrap();
        let _ = frame.finish().unwrap();
    }
    let [b, g, rr, _] = px(&read(&r, &target), 5, 5);
    assert!(b.abs_diff(127) <= 1 && g == 0 && rr.abs_diff(128) <= 1, "half blue, half red: {:?}", (b, g, rr));
}

#[test]
fn a_scaled_texture_is_sampled_across_dst() {
    let (mut r, mut target) = setup();
    // 2x1: left white, right green
    let data = [255u8, 255, 255, 255, 0, 255, 0, 255];
    let tex = r.import_memory(&data, Fourcc::Argb8888, (2, 1).into(), false).unwrap();
    {
        let mut fb = r.bind(&mut target).unwrap();
        let mut frame = r.render(&mut fb, size(), Transform::Normal).unwrap();
        frame.clear(Color32F::new(0.0, 0.0, 0.0, 1.0), &[full()]).unwrap();
        frame
            .render_texture_from_to(&tex, Rectangle::from_size((2.0, 1.0).into()), full(), &[full()], &[], Transform::Normal, 1.0)
            .unwrap();
        let _ = frame.finish().unwrap();
    }
    let img = read(&r, &target);
    assert_eq!(px(&img, 1, 6), [255, 255, 255, 255], "left half from the left texel");
    assert_eq!(px(&img, 6, 1), [0, 255, 0, 255], "right half from the right texel");
}
