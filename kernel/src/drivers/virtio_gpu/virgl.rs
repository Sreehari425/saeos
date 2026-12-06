//! Classic VirGL capability discovery and a kernel-owned rendering test.

use super::protocol::HEADER_SIZE;
use super::{ControlQueue, MAX_RESPONSE, PciDevice, Response};

const NUM_CAPSETS: u32 = 12;
const GET_CAPSET_INFO: u32 = 0x0108;
const GET_CAPSET: u32 = 0x0109;
const OK_CAPSET_INFO: Response = Response::new(0x1102, 16);
const OK_CAPSET: u32 = 0x1103;
const CAPSET_VIRGL: u32 = 1;
const MAX_CAPSETS: u32 = 16;

pub(super) fn discover(queue: &mut ControlQueue, device: &PciDevice) -> Result<bool, &'static str> {
    let count = queue.transport.read_config_u32(device, NUM_CAPSETS)?;
    if count > MAX_CAPSETS {
        return Err("too many VirtIO GPU capability sets");
    }
    for index in 0..count {
        let info = queue.request(GET_CAPSET_INFO, 0, &[index, 0], OK_CAPSET_INFO)?;
        let [id, version, size] = core::array::from_fn(|i| {
            u32::from_le_bytes(info[i * 4..i * 4 + 4].try_into().unwrap())
        });
        if id == CAPSET_VIRGL {
            if !(4..=MAX_RESPONSE - HEADER_SIZE).contains(&size) {
                return Err("invalid VirGL capability set size");
            }
            let caps = queue.request(
                GET_CAPSET,
                0,
                &[id, version],
                Response::new(OK_CAPSET, size),
            )?;
            if u32::from_le_bytes(caps[..4].try_into().unwrap()) != version {
                return Err("unexpected VirGL capability set version");
            }
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(feature = "user-test")]
pub(super) use smoke::check_offscreen;

#[cfg(feature = "user-test")]
mod smoke {
    use super::super::{ControlQueue, DmaBuffer, DmaConstraints, Gpu, OK_NODATA};

    const CTX_CREATE: u32 = 0x0200;
    const CTX_DESTROY: u32 = 0x0201;
    const CTX_ATTACH_RESOURCE: u32 = 0x0202;
    const CTX_DETACH_RESOURCE: u32 = 0x0203;
    const RESOURCE_CREATE_3D: u32 = 0x0204;
    const TRANSFER_FROM_HOST_3D: u32 = 0x0206;
    const SUBMIT_3D: u32 = 0x0207;
    const RESOURCE_UNREF: u32 = 0x0102;
    const RESOURCE_DETACH_BACKING: u32 = 0x0107;

    // The GPU resource namespace is per adapter. The first legacy scanout uses ID 1.
    const TARGET: u32 = 2;
    const CONTEXT: u32 = 1;
    const SURFACE: u32 = 1;
    const SIDE: u32 = 16;
    const STRIDE: u32 = SIDE * 4;
    const SIZE: u32 = SIDE * STRIDE;

    // Classic VirGL opcodes and enums from Mesa's virgl_protocol.h and virgl_hw.h.
    const CREATE_OBJECT: u32 = 1;
    const DESTROY_OBJECT: u32 = 3;
    const SET_FRAMEBUFFER_STATE: u32 = 5;
    const CLEAR: u32 = 7;
    const OBJECT_SURFACE: u32 = 8;
    const TEXTURE_2D: u32 = 2;
    const B8G8R8A8_UNORM: u32 = 1;
    const BIND_RENDER_TARGET: u32 = 1 << 1;
    const CLEAR_COLOR0: u32 = 1 << 2;

    const fn header(command: u32, object: u32, words: u32) -> u32 {
        command | (object << 8) | (words << 16)
    }

    fn context_command(
        queue: &mut ControlQueue,
        command: u32,
        words: &[u32],
    ) -> Result<(), &'static str> {
        queue
            .request(command, CONTEXT, words, OK_NODATA)
            .map(|_| ())
    }

    fn submit<const N: usize>(
        queue: &mut ControlQueue,
        mut packet: [u32; N],
    ) -> Result<(), &'static str> {
        // The size excludes the two words preceding the VirGL command stream.
        packet[0] = core::mem::size_of_val(&packet[2..]) as u32;
        context_command(queue, SUBMIT_3D, &packet)
    }

    fn run(queue: &mut ControlQueue, backing: &mut DmaBuffer) -> Result<(), &'static str> {
        let mut create_context = [0; 18];
        create_context[0] = 11;
        create_context[2..5].copy_from_slice(&[
            u32::from_le_bytes(*b"saeo"),
            u32::from_le_bytes(*b"s-vi"),
            u32::from_le_bytes(*b"rgl\0"),
        ]);
        context_command(queue, CTX_CREATE, &create_context)?;
        queue.command(
            RESOURCE_CREATE_3D,
            &[
                TARGET,
                TEXTURE_2D,
                B8G8R8A8_UNORM,
                BIND_RENDER_TARGET,
                SIDE,
                SIDE,
                1,
                1, // width, height, depth, array size
                0,
                0,
                1,
                0, // base mip level only, no MSAA, top-left origin, padding
            ],
        )?;
        queue.attach_backing(TARGET, backing)?;
        context_command(queue, CTX_ATTACH_RESOURCE, &[TARGET, 0])?;
        submit(
            queue,
            [
                0,
                0,
                header(CREATE_OBJECT, OBJECT_SURFACE, 5),
                SURFACE,
                TARGET,
                B8G8R8A8_UNORM,
                0,
                0,
                header(SET_FRAMEBUFFER_STATE, 0, 3),
                1,
                0,
                SURFACE,
            ],
        )?;

        let one = 1.0_f32.to_bits();
        for (red, green, pixel) in [(one, 0, [0, 0, 255, 255]), (0, one, [0, 255, 0, 255])] {
            submit(
                queue,
                [
                    0,
                    0,
                    header(CLEAR, 0, 8),
                    CLEAR_COLOR0,
                    red,
                    green,
                    0,
                    one,
                    0,
                    0,
                    0,
                ],
            )?;
            backing.as_mut_slice().fill(0xa5);
            backing.sync_for_device();
            context_command(
                queue,
                TRANSFER_FROM_HOST_3D,
                &[
                    0, 0, 0, SIDE, SIDE, 1, // box
                    0, 0, TARGET, 0, STRIDE, SIZE, // offset, resource, level, strides
                ],
            )?;
            backing.sync_for_cpu();
            if !backing
                .as_slice()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|bgra| *bgra == pixel)
            {
                return Err("VirGL offscreen readback pixel mismatch");
            }
        }

        submit(
            queue,
            [
                0,
                0,
                header(SET_FRAMEBUFFER_STATE, 0, 2),
                0,
                0,
                header(DESTROY_OBJECT, OBJECT_SURFACE, 1),
                SURFACE,
            ],
        )?;
        context_command(queue, CTX_DETACH_RESOURCE, &[TARGET, 0])?;
        context_command(queue, CTX_DESTROY, &[])?;
        queue.command(RESOURCE_DETACH_BACKING, &[TARGET, 0])?;
        queue.command(RESOURCE_UNREF, &[TARGET, 0])
    }

    pub(in crate::drivers::virtio_gpu) fn check_offscreen(
        gpu: &mut Gpu,
    ) -> Result<(), &'static str> {
        let mut backing = gpu
            .control
            .as_ref()
            .unwrap()
            .transport
            .alloc_dma(SIZE as usize, DmaConstraints::BELOW_4G)
            .map_err(|_| "could not allocate VirGL readback backing")?;
        let result = run(gpu.control.as_mut().unwrap(), &mut backing);
        if result.is_err() && !gpu.stop_adapter() {
            core::mem::forget(backing);
        }
        result
    }
}
