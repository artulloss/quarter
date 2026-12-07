//! Quarter patch: plain shader data in ordinary uniform buffers.
//!
//! Blade binds plain data (`ShaderBinding::Plain`) as inline uniform blocks.
//! Drivers without `VK_EXT_inline_uniform_block` (such as Unkernel's
//! WebGPU-backed `kwvk`) get a `UNIFORM_BUFFER` descriptor instead, pointing
//! into a per-command-buffer arena of host-visible, coherent memory. SPIR-V
//! decorates both the same way (`Block` in the `Uniform` storage class), so
//! shaders are unchanged. The arena is reset when its command buffer is
//! restarted, which happens only after the GPU finished with it.

use ash::vk;

/// Present on `Device` when plain data uses uniform buffers.
#[derive(Clone, Debug)]
pub struct UniformFallback {
    /// Memory types that are both host-visible and host-coherent.
    pub host_coherent_types: u32,
    /// `minUniformBufferOffsetAlignment`.
    pub alignment: u64,
}

#[derive(Debug)]
struct Chunk {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    ptr: *mut u8,
    size: u64,
}

/// Bump allocator over a few mapped buffers; grows by doubling.
#[derive(Debug, Default)]
pub struct UniformArena {
    chunks: Vec<Chunk>,
    /// Chunk being filled, and the next free byte in it.
    current: usize,
    offset: u64,
}

const FIRST_CHUNK: u64 = 64 * 1024;

impl UniformArena {
    /// Copies `bytes` into the arena and returns where they landed.
    pub fn push(
        &mut self,
        device: &super::Device,
        fallback: &UniformFallback,
        bytes: &[u8],
    ) -> vk::DescriptorBufferInfo {
        let size = bytes.len() as u64;
        loop {
            if let Some(chunk) = self.chunks.get(self.current) {
                let start = self.offset.next_multiple_of(fallback.alignment);
                if start + size <= chunk.size {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            bytes.as_ptr(),
                            chunk.ptr.add(start as usize),
                            bytes.len(),
                        )
                    };
                    self.offset = start + size;
                    return vk::DescriptorBufferInfo {
                        buffer: chunk.buffer,
                        offset: start,
                        range: size,
                    };
                }
                if self.current + 1 < self.chunks.len() {
                    self.current += 1;
                    self.offset = 0;
                    continue;
                }
            }
            let last = self.chunks.last().map_or(FIRST_CHUNK / 2, |c| c.size);
            let chunk_size = (last * 2).max(size.next_multiple_of(fallback.alignment));
            self.chunks.push(create_chunk(device, fallback, chunk_size));
            self.current = self.chunks.len() - 1;
            self.offset = 0;
        }
    }

    /// Makes all chunks reusable; call only once the GPU is done with them.
    pub fn reset(&mut self) {
        self.current = 0;
        self.offset = 0;
    }

    pub fn destroy(&mut self, device: &super::Device) {
        for chunk in self.chunks.drain(..) {
            unsafe {
                device.core.destroy_buffer(chunk.buffer, None);
                device.core.free_memory(chunk.memory, None);
            }
        }
    }
}

fn create_chunk(device: &super::Device, fallback: &UniformFallback, size: u64) -> Chunk {
    let info = vk::BufferCreateInfo::default()
        .size(size)
        .usage(vk::BufferUsageFlags::UNIFORM_BUFFER)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    unsafe {
        let buffer = device.core.create_buffer(&info, None).unwrap();
        let requirements = device.core.get_buffer_memory_requirements(buffer);
        let types = requirements.memory_type_bits & fallback.host_coherent_types;
        assert_ne!(types, 0, "no host-coherent memory for uniform buffers");
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(types.trailing_zeros());
        let memory = device.core.allocate_memory(&alloc, None).unwrap();
        device.core.bind_buffer_memory(buffer, memory, 0).unwrap();
        let ptr = device
            .core
            .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            .unwrap() as *mut u8;
        log::info!("Uniform fallback: allocated a {} KiB chunk", size / 1024);
        Chunk {
            buffer,
            memory,
            ptr,
            size,
        }
    }
}

// SAFETY: the mapping is owned by the arena, which lives in a command buffer
// that only one thread records at a time.
unsafe impl Send for Chunk {}
unsafe impl Sync for Chunk {}
