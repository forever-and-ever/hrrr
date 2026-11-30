const VISIBLE_SAMPLE_PITCH: f32 = 16.0;
use crate::{
    model::{FieldGrid, FrameKey, LambertGrid},
    spec::Scale,
};
use bytemuck::{Pod, Zeroable};
use eternalist_apps::{
    Capabilities,
    egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor, wgpu},
};
use eternalist_cartography::{Frame, PROJECTION_WGSL, lon_lat};
use std::sync::Arc;

const SCALE_CAPACITY: usize = 128;
const FIELD_MESH_CELLS: u32 = 64 * 64;

/// How the map spends the GPU.
///
/// Under a free GPU budget the field is sampled per fragment across the whole
/// viewport and vector fills are drawn every frame. A constrained GPU meshes
/// the field so projection work moves to the vertex stage, and bakes vector
/// fills into material tiles that are then composited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tier {
    Direct,
    Baked,
}

impl Tier {
    #[must_use]
    pub const fn for_capabilities(capabilities: Capabilities) -> Self {
        if capabilities.power_unconstrained {
            Self::Direct
        } else {
            Self::Baked
        }
    }
}

#[derive(Clone)]
pub struct FieldPaint {
    pub key: FrameKey,
    pub field: Arc<FieldGrid>,
    pub scale: Scale,
    pub frame: Frame,
}

impl CallbackTrait for FieldPaint {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(gpu) = resources.get_mut::<MapGpu>() {
            gpu.prepare(device, queue, self);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &CallbackResources,
    ) {
        if let Some(gpu) = resources.get::<MapGpu>() {
            pass.set_pipeline(&gpu.pipeline);
            pass.set_bind_group(0, &gpu.bind, &[]);
            match gpu.tier {
                Tier::Direct => pass.draw(0..3, 0..1),
                Tier::Baked => pass.draw(0..6, 0..FIELD_MESH_CELLS),
            }
        }
    }
}

pub struct MapGpu {
    tier: Tier,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    uniform_value: Option<Uniform>,
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
    resident: Option<FrameKey>,
    extent: [u32; 2],
}

impl MapGpu {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, tier: Tier) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hrrr-field"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(size_of::<Uniform>() as u64),
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hrrr-field"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hrrr-field"),
            source: wgpu::ShaderSource::Wgsl([PROJECTION_WGSL, WGSL].concat().into()),
        });
        let (vertex_entry, fragment_entry) = match tier {
            Tier::Direct => ("vertex", "fragment"),
            Tier::Baked => ("mesh_vertex", "mesh_fragment"),
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hrrr-field"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some(vertex_entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(fragment_entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hrrr-field-uniform"),
            size: size_of::<Uniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let texture = field_texture(device, [1, 1]);
        let bind = field_bind(device, &layout, &texture, &uniform);
        Self {
            tier,
            pipeline,
            layout,
            uniform,
            uniform_value: None,
            texture,
            bind,
            resident: None,
            extent: [1, 1],
        }
    }

    fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, paint: &FieldPaint) {
        let extent = [paint.field.width, paint.field.height];
        if self.extent != extent {
            self.texture = field_texture(device, extent);
            self.bind = field_bind(device, &self.layout, &self.texture, &self.uniform);
            self.extent = extent;
            self.resident = None;
        }
        if self.resident != Some(paint.key) {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&paint.field.values),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(paint.field.width * size_of::<f32>() as u32),
                    rows_per_image: Some(paint.field.height),
                },
                wgpu::Extent3d {
                    width: paint.field.width,
                    height: paint.field.height,
                    depth_or_array_layers: 1,
                },
            );
            self.resident = Some(paint.key);
        }
        let uniform = Uniform::forge(paint);
        if self
            .uniform_value
            .is_none_or(|current| bytemuck::bytes_of(&current) != bytemuck::bytes_of(&uniform))
        {
            queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
            self.uniform_value = Some(uniform);
        }
    }
}

fn field_texture(device: &wgpu::Device, extent: [u32; 2]) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hrrr-field"),
        size: wgpu::Extent3d {
            width: extent[0],
            height: extent[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[wgpu::TextureFormat::R32Float],
    })
}

fn field_bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    texture: &wgpu::Texture,
    uniform: &wgpu::Buffer,
) -> wgpu::BindGroup {
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("hrrr-field"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: uniform.as_entire_binding(),
            },
        ],
    })
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniform {
    world: [f32; 4],
    grid: [u32; 2],
    bin_count: u32,
    _pad_a: u32,
    affine: [f32; 2],
    contour_width: f32,
    _pad_b: f32,
    contour: [f32; 4],
    lambert_a: [f32; 4],
    lambert_b: [f32; 4],
    ceilings: [[f32; 4]; SCALE_CAPACITY],
    colors: [[f32; 4]; SCALE_CAPACITY],
}

impl Uniform {
    fn forge(paint: &FieldPaint) -> Self {
        let mut ceilings = [[0.0; 4]; SCALE_CAPACITY];
        let mut colors = [[0.0; 4]; SCALE_CAPACITY];
        for (slot, bin) in paint.scale.bins.iter().take(SCALE_CAPACITY).enumerate() {
            ceilings[slot][0] = bin.ceiling;
            colors[slot] = [
                srgb_to_linear(bin.srgb[0]),
                srgb_to_linear(bin.srgb[1]),
                srgb_to_linear(bin.srgb[2]),
                f32::from(bin.srgb[3]) / 255.0,
            ];
        }
        let LambertGrid {
            cone,
            radius_factor,
            origin_rho,
            central_lon,
            first_xy,
            spacing,
        } = paint.field.projection;
        Self {
            world: paint.frame.world_bounds().map(|v| v as f32),
            grid: [paint.field.width, paint.field.height],
            bin_count: u32::try_from(paint.scale.bins.len().min(SCALE_CAPACITY)).unwrap_or(0),
            _pad_a: 0,
            affine: paint.scale.unit.affine(),
            contour_width: paint.scale.contour.width_points,
            _pad_b: 0.0,
            contour: [
                srgb_to_linear(paint.scale.contour.srgb[0]),
                srgb_to_linear(paint.scale.contour.srgb[1]),
                srgb_to_linear(paint.scale.contour.srgb[2]),
                f32::from(paint.scale.contour.srgb[3]) / 255.0,
            ],
            lambert_a: [
                cone as f32,
                radius_factor as f32,
                origin_rho as f32,
                central_lon as f32,
            ],
            lambert_b: [
                first_xy[0] as f32,
                first_xy[1] as f32,
                spacing[0] as f32,
                spacing[1] as f32,
            ],
            ceilings,
            colors,
        }
    }
}

fn srgb_to_linear(channel: u8) -> f32 {
    let encoded = f32::from(channel) / 255.0;
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

pub fn grid_at(field: &FieldGrid, world: [f64; 2]) -> [f64; 2] {
    let [longitude, latitude] = lon_lat(world);
    field.projection.grid_at_lon_lat(longitude, latitude)
}

pub fn visible_peak(field: &FieldGrid, frame: Frame) -> Option<f32> {
    let rect = frame.rect;
    let columns = (rect.width() / VISIBLE_SAMPLE_PITCH).ceil().max(1.0) as u32;
    let rows = (rect.height() / VISIBLE_SAMPLE_PITCH).ceil().max(1.0) as u32;
    let mut peak: Option<f32> = None;
    for row in 0..rows {
        let y = egui::lerp(rect.y_range(), (row as f32 + 0.5) / rows as f32);
        for column in 0..columns {
            let x = egui::lerp(rect.x_range(), (column as f32 + 0.5) / columns as f32);
            let [i, j] = grid_at(field, frame.world_at_raw(egui::pos2(x, y))).map(f64::round);
            if !(0.0..f64::from(field.width)).contains(&i)
                || !(0.0..f64::from(field.height)).contains(&j)
            {
                continue;
            }
            if let Some(value) = field
                .at(i as u32, j as u32)
                .filter(|value| value.is_finite())
            {
                peak = Some(peak.map_or(value, |peak| peak.max(value)));
            }
        }
    }
    peak
}

const WGSL: &str = r"
struct Uniform {
    world: vec4f,
    grid: vec2u,
    bin_count: u32,
    pad_a: u32,
    affine: vec2f,
    contour_width: f32,
    pad_b: f32,
    contour: vec4f,
    lambert_a: vec4f,
    lambert_b: vec4f,
    ceilings: array<vec4f, 128>,
    colors: array<vec4f, 128>,
};

@group(0) @binding(0) var field: texture_2d<f32>;
@group(0) @binding(1) var<uniform> u: Uniform;

struct VertexOut {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
};

struct MeshOut {
    @builtin(position) position: vec4f,
    @location(0) cell: vec2f,
};

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> VertexOut {
    let positions = array(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let uvs = array(vec2f(0.0, 1.0), vec2f(2.0, 1.0), vec2f(0.0, -1.0));
    var out: VertexOut;
    out.position = vec4f(positions[index], 0.0, 1.0);
    out.uv = uvs[index];
    return out;
}

@vertex
fn mesh_vertex(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> MeshOut {
    let edge = 64u;
    let offsets = array(
        vec2u(0u, 0u),
        vec2u(1u, 0u),
        vec2u(0u, 1u),
        vec2u(0u, 1u),
        vec2u(1u, 0u),
        vec2u(1u, 1u),
    );
    let tile = vec2u(instance_index % edge, instance_index / edge);
    let uv = vec2f(tile + offsets[vertex_index]) / f32(edge);
    let world = mix(u.world.xy, u.world.zw, uv);
    var out: MeshOut;
    out.position = vec4f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    out.cell = grid_at(world);
    return out;
}

fn grid_at(world: vec2f) -> vec2f {
    let lon_lat = mercator_lon_lat(world);
    let longitude = lon_lat.x;
    let latitude = lon_lat.y;
    let cone = u.lambert_a.x;
    let rho = u.lambert_a.y / pow(tan(0.78539816339 + latitude * 0.5), cone);
    let delta = longitude - u.lambert_a.w;
    let theta = cone * atan2(sin(delta), cos(delta));
    let xy = vec2f(rho * sin(theta), u.lambert_a.z - rho * cos(theta));
    return (xy - u.lambert_b.xy) / u.lambert_b.zw;
}

fn raw_at(cell: vec2f) -> f32 {
    let lo = vec2i(floor(cell));
    let hi = lo + vec2i(1);
    let edge = vec2i(u.grid) - vec2i(1);
    let a = textureLoad(field, clamp(lo, vec2i(0), edge), 0).x;
    let b = textureLoad(field, clamp(vec2i(hi.x, lo.y), vec2i(0), edge), 0).x;
    let c = textureLoad(field, clamp(vec2i(lo.x, hi.y), vec2i(0), edge), 0).x;
    let d = textureLoad(field, clamp(hi, vec2i(0), edge), 0).x;
    let f = fract(cell);
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

fn bin_slot(value: f32) -> u32 {
    var lo = 0u;
    var hi = u.bin_count;
    while lo < hi {
        let mid = (lo + hi) / 2u;
        if value <= u.ceilings[mid].x {
            hi = mid;
        } else {
            lo = mid + 1u;
        }
    }
    return min(lo, u.bin_count - 1u);
}

fn bin_color(value: f32) -> vec4f {
    if u.bin_count == 0u { return vec4f(0.0); }
    return u.colors[bin_slot(value)];
}

// Classify IEEE-754 bits directly: floating self-comparisons may be folded
// under backend fast-math, turning missing GRIB cells into terminal-bin color.
fn non_finite(value: f32) -> bool {
    return (bitcast<u32>(value) & 0x7f800000u) == 0x7f800000u;
}

fn incise_contours(value: f32, base: vec4f) -> vec4f {
    if u.bin_count <= 1u || u.contour_width <= 0.0 { return base; }
    let slope = fwidth(value);
    if slope <= 0.000001 { return base; }
    let slot = bin_slot(value);
    var distance = 1e20;
    if slot + 1u < u.bin_count {
        distance = abs(value - u.ceilings[slot].x) / slope;
    }
    if slot > 0u {
        distance = min(distance, abs(value - u.ceilings[slot - 1u].x) / slope);
    }
    let coverage = 1.0 - smoothstep(u.contour_width, u.contour_width + 0.85, distance);
    let ink = coverage * u.contour.a;
    return vec4f(mix(base.rgb, u.contour.rgb, ink), max(base.a, ink));
}

fn color_at(cell: vec2f) -> vec4f {
    let edge = vec2f(u.grid - vec2u(1u));
    if non_finite(cell.x)
        || non_finite(cell.y)
        || any(cell < vec2f(0.0))
        || any(cell > edge) {
        return vec4f(0.0);
    }
    let raw = raw_at(cell);
    if non_finite(raw) { return vec4f(0.0); }
    let value = raw * u.affine.x + u.affine.y;
    return incise_contours(value, bin_color(value));
}

@fragment
fn fragment(in: VertexOut) -> @location(0) vec4f {
    let world = mix(u.world.xy, u.world.zw, in.uv);
    return color_at(grid_at(world));
}

@fragment
fn mesh_fragment(in: MeshOut) -> @location(0) vec4f {
    return color_at(in.cell);
}
";
