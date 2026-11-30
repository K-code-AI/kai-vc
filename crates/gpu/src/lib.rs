//! The card side of the pool.
//!
//! [`Gpu::import`] takes a [`pool::Pool`] and hands back a `VkDeviceMemory` whose storage *is*
//! those bytes - no staging, no upload, no copy. [`Texture::over`] puts a linear sampled image on
//! top of it, which the CPU fills by writing to the pool and the card then reads. That is the
//! claim the reference line cannot make, and it is the reason this layer exists.
//!
//! What is proven here is the binding, as a test. What such a texture costs is measured in
//! `spike/uma-texel.c`, and the numbers that decide where a resource lives are in
//! [`pool::measured`].

use std::ffi::c_void;

use ash::ext::external_memory_host;
use ash::vk;
use ash::{Device, Entry, Instance};
use pool::Pool;

/// Everything that can stop us reaching a device, named, so the log says which.
#[derive(Debug)]
pub enum Error {
	Loading(ash::LoadingError),
	Vk(vk::Result),
	NoDevice,
	NoQueue,
	/// The driver will not put this pointer into a device memory object.
	NoImport,
	/// No memory type satisfies both the image's bits and the host's access.
	NoMemoryType,
}

impl std::fmt::Display for Error {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Error::Loading(e) => write!(f, "no Vulkan loader: {e}"),
			Error::Vk(r) => write!(f, "vulkan: {r}"),
			Error::NoDevice => write!(f, "no Vulkan device"),
			Error::NoQueue => write!(f, "no queue that can compute and copy"),
			Error::NoImport => write!(f, "the driver refused to import our host pointer"),
			Error::NoMemoryType => write!(f, "no memory type both sides can use"),
		}
	}
}

impl std::error::Error for Error {}

impl From<vk::Result> for Error {
	fn from(r: vk::Result) -> Self {
		Error::Vk(r)
	}
}

impl From<ash::LoadingError> for Error {
	fn from(e: ash::LoadingError) -> Self {
		Error::Loading(e)
	}
}

/// A device, one queue, and the memory map of the machine behind it.
pub struct Gpu {
	instance: Instance,
	/// Declared after the instance because the instance borrows it; the fields drop in this
	/// order, and `Drop` tears the Vulkan objects down before any of that.
	/// Kept alive so the instance always has a loader underneath it; never read on purpose.
	#[allow(dead_code)]
	entry: Entry,
	device: Device,
	host_memory: external_memory_host::Device,
	queue: vk::Queue,
	family: u32,
	memory: vk::PhysicalDeviceMemoryProperties,
	name: String,
}

impl Gpu {
	/// Open the discrete device, or the only one. `VK_EXT_external_memory_host` is not optional:
	/// without it there is no pool, so failing to enable it is fatal rather than a degraded mode.
	pub fn open() -> Result<Gpu, Error> {
		let entry = unsafe { Entry::load() }?;
		let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
		let instance = unsafe {
			entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None)?
		};
		let devices = unsafe { instance.enumerate_physical_devices()? };
		if devices.is_empty() {
			return Err(Error::NoDevice);
		}
		let physical = *devices
			.iter()
			.find(|d| {
				unsafe { instance.get_physical_device_properties(**d) }.device_type
					== vk::PhysicalDeviceType::DISCRETE_GPU
			})
			.unwrap_or(&devices[0]);
		let name = {
			let props = unsafe { instance.get_physical_device_properties(physical) };
			let bytes: Vec<u8> = props
				.device_name
				.iter()
				.take_while(|c| **c != 0)
				.map(|c| *c as u8)
				.collect();
			String::from_utf8_lossy(&bytes).into_owned()
		};
		let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
		// Any queue that can copy will do for the binding; a queue that can also compute will do
		// for the shaders. We take the first that can do either, and record which.
		let family = families
			.iter()
			.position(|f| {
				f.queue_flags.intersects(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
			})
			.ok_or(Error::NoQueue)? as u32;

		let names = [vk::EXT_EXTERNAL_MEMORY_HOST_NAME.as_ptr()];
		let priorities = [1.0f32];
		let queues = [vk::DeviceQueueCreateInfo::default()
			.queue_family_index(family)
			.queue_priorities(&priorities)];
		let ci = vk::DeviceCreateInfo::default()
			.queue_create_infos(&queues)
			.enabled_extension_names(&names);
		let device = unsafe { instance.create_device(physical, &ci, None)? };
		let host_memory = external_memory_host::Device::new(&instance, &device);
		let queue = unsafe { device.get_device_queue(family, 0) };
		let memory = unsafe { instance.get_physical_device_memory_properties(physical) };
		Ok(Gpu {
			instance,
			entry,
			device,
			host_memory,
			queue,
			family,
			memory,
			name,
		})
	}

	pub fn name(&self) -> &str {
		&self.name
	}

	pub fn family(&self) -> u32 {
		self.family
	}

	/// The first memory type in `bits` carrying all of `want`, preferring `prefer` on the first
	/// pass. On this machine the answer for anything the CPU touches is type #3 - system, visible,
	/// coherent, cached - and the second pass exists so a driver that offers no cached type still
	/// gets a working answer instead of none.
	fn pick_type(
		&self,
		bits: u32,
		want: vk::MemoryPropertyFlags,
		prefer: vk::MemoryPropertyFlags,
	) -> Option<u32> {
		for pass in 0..2 {
			for i in 0..self.memory.memory_type_count as usize {
				let ty = self.memory.memory_types[i];
				if bits & (1 << i) == 0 || !ty.property_flags.contains(want) {
					continue;
				}
				if pass == 0 && !ty.property_flags.contains(prefer) {
					continue;
				}
				return Some(i as u32);
			}
		}
		None
	}

	/// Import a range of the pool as device memory. The bytes do not move: this is a statement
	/// about the same pages, not a transfer of them.
	///
	/// # Safety
	/// `pool` must outlive the returned [`Memory`], and the range must stay mapped and writable
	/// for as long as the card can reach it.
	pub unsafe fn import(&self, pool: &Pool, offset: usize, len: usize) -> Result<Memory, Error> {
		let at = unsafe { pool.host_pointer().add(offset) };
		// ash exposes this extension as raw function pointers, which is honest: the loader does
		// not export the symbol either, and the C spikes had to resolve it the same way.
		let mut props = vk::MemoryHostPointerPropertiesEXT::default();
		let result = unsafe {
			(self.host_memory.fp().get_memory_host_pointer_properties_ext)(
				self.device.handle(),
				vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT,
				at as *const c_void,
				&mut props,
			)
		};
		if result != vk::Result::SUCCESS {
			return Err(Error::Vk(result));
		}
		let want = vk::MemoryPropertyFlags::HOST_VISIBLE;
		let prefer = vk::MemoryPropertyFlags::HOST_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED;
		let index = self
			.pick_type(props.memory_type_bits, want, prefer)
			.ok_or(Error::NoMemoryType)?;
		let mut import = vk::ImportMemoryHostPointerInfoEXT::default()
			.handle_type(vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT)
			.host_pointer(at as *mut c_void);
		let ai = vk::MemoryAllocateInfo::default()
			.allocation_size(len as u64)
			.memory_type_index(index)
			.push_next(&mut import);
		let memory = unsafe { self.device.allocate_memory(&ai, None) }.map_err(|_| Error::NoImport)?;
		Ok(Memory { memory, len, type_index: index })
	}

	/// Run command buffers and wait. Deliberately blunt: batching and queues belong to the host
	/// design, not to the binding, and an honest wait first means a later measurement is not
	/// confounded by a clever one.
	pub fn submit_and_wait(&self, list: &[vk::CommandBuffer]) -> Result<(), Error> {
		let submit = vk::SubmitInfo::default().command_buffers(list);
		unsafe { self.device.queue_submit(self.queue, &[submit], vk::Fence::null())? };
		unsafe { self.device.queue_wait_idle(self.queue)? };
		Ok(())
	}

	pub(crate) fn device(&self) -> &Device {
		&self.device
	}

	/// A transient command buffer, from a pool allowed to reset it. Forgetting that reset is
	/// required before recording a second time cost a whole spike's worth of zeros: the dispatches
	/// were never recorded and nothing complained.
	pub(crate) fn command_buffer(&self) -> Result<Cmd, Error> {
		let pool = unsafe {
			self.device.create_command_pool(
				&vk::CommandPoolCreateInfo::default()
					.flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
					.queue_family_index(self.family),
				None,
			)?
		};
		let list = unsafe {
			self.device.allocate_command_buffers(
				&vk::CommandBufferAllocateInfo::default()
					.command_pool(pool)
					.level(vk::CommandBufferLevel::PRIMARY)
					.command_buffer_count(1),
			)?
		}[0];
		Ok(Cmd { pool, list })
	}
}

impl Drop for Gpu {
	fn drop(&mut self) {
		unsafe {
			self.device.device_wait_idle().ok();
			self.device.destroy_device(None);
			self.instance.destroy_instance(None);
		}
	}
}

/// Device memory whose storage belongs to the CPU.
pub struct Memory {
	memory: vk::DeviceMemory,
	len: usize,
	type_index: u32,
}

impl Memory {
	pub fn handle(&self) -> vk::DeviceMemory {
		self.memory
	}

	/// Which memory type the driver accepted, for the log. Type #3 here is the visible, coherent,
	/// cached one, and anything the CPU touches wants it.
	pub fn type_index(&self) -> u32 {
		self.type_index
	}

	pub fn len(&self) -> usize {
		self.len
	}

	pub fn is_empty(&self) -> bool {
		self.len == 0
	}
}

/// A linear sampled image over imported host memory. Linear because optimal tiling cannot be
/// host-backed on this driver, and free because it measured free: linear samples at the same rate
/// as optimal, and the driver's linear pitch has no padding.
pub struct Texture<'a> {
	gpu: &'a Gpu,
	image: vk::Image,
	view: vk::ImageView,
	width: u32,
	height: u32,
}

impl<'a> Texture<'a> {
	/// Put a `width` x `height` `R32_UINT` texture over `mem`.
	///
	/// The initial layout is `GENERAL` rather than `UNDEFINED` because the bytes are already
	/// there, written by the CPU. Saying `UNDEFINED` tells the driver it may discard them, which
	/// is precisely the assumption this design cannot afford.
	pub fn over(gpu: &'a Gpu, mem: &Memory, width: u32, height: u32) -> Result<Texture<'a>, Error> {
		let device = gpu.device();
		let ci = vk::ImageCreateInfo::default()
			.image_type(vk::ImageType::TYPE_2D)
			.format(vk::Format::R32_UINT)
			.extent(vk::Extent3D { width, height, depth: 1 })
			// ash's `default()` zeroes the struct; Vulkan's own defaults are not zero. samples,
			// mip_levels and array_layers all have to be said out loud, or the driver answers
			// ERROR_FORMAT_NOT_SUPPORTED to an image that is otherwise perfectly ordinary - which
			// is how this was found, and why every `default()` here is read rather than trusted.
			.samples(vk::SampleCountFlags::TYPE_1)
			.mip_levels(1)
			.array_layers(1)
			.tiling(vk::ImageTiling::LINEAR)
			.initial_layout(vk::ImageLayout::GENERAL)
			.usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
			.sharing_mode(vk::SharingMode::EXCLUSIVE);
		let image = unsafe { device.create_image(&ci, None)? };
		let reqs = unsafe { device.get_image_memory_requirements(image) };
		if reqs.size > mem.len as u64 {
			unsafe { device.destroy_image(image, None) };
			return Err(Error::NoImport);
		}
		unsafe { device.bind_image_memory(image, mem.handle(), 0)? };
		let view = unsafe {
			device.create_image_view(
				&vk::ImageViewCreateInfo::default()
					.image(image)
					.view_type(vk::ImageViewType::TYPE_2D)
					.format(vk::Format::R32_UINT)
					.subresource_range(vk::ImageSubresourceRange {
						aspect_mask: vk::ImageAspectFlags::COLOR,
						base_mip_level: 0,
						level_count: 1,
						base_array_layer: 0,
						layer_count: 1,
					}),
				None,
			)?
		};
		Ok(Texture { gpu, image, view, width, height })
	}

	pub fn view(&self) -> vk::ImageView {
		self.view
	}

	pub fn size(&self) -> (u32, u32) {
		(self.width, self.height)
	}

	/// Copy the texture out through a host-visible buffer. This is the copy we exist to delete;
	/// here it is the instrument that says whether the card saw what the CPU wrote.
	pub fn read_back(&self) -> Result<Vec<u32>, Error> {
		let device = self.gpu.device();
		let bytes = (self.width as usize) * (self.height as usize) * 4;
		let buffer = unsafe {
			device.create_buffer(
				&vk::BufferCreateInfo::default()
					.size(bytes as u64)
					.usage(vk::BufferUsageFlags::TRANSFER_DST),
				None,
			)?
		};
		let reqs = unsafe { device.get_buffer_memory_requirements(buffer) };
		let index = self
			.gpu
			.pick_type(
				reqs.memory_type_bits,
				vk::MemoryPropertyFlags::HOST_VISIBLE,
				vk::MemoryPropertyFlags::HOST_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED,
			)
			.ok_or(Error::NoMemoryType)?;
		let memory = unsafe {
			device.allocate_memory(
				&vk::MemoryAllocateInfo::default()
					.allocation_size(reqs.size)
					.memory_type_index(index),
				None,
			)?
		};
		unsafe { device.bind_buffer_memory(buffer, memory, 0)? };
		let mapped =
			unsafe { device.map_memory(memory, 0, bytes as u64, vk::MemoryMapFlags::empty())? };

		let cmd = self.gpu.command_buffer()?;
		let region = vk::BufferImageCopy::default()
			.buffer_offset(0)
			.image_subresource(vk::ImageSubresourceLayers {
				aspect_mask: vk::ImageAspectFlags::COLOR,
				mip_level: 0,
				base_array_layer: 0,
				layer_count: 1,
			})
			.image_extent(vk::Extent3D { width: self.width, height: self.height, depth: 1 });
		unsafe {
			device.begin_command_buffer(
				cmd.list,
				&vk::CommandBufferBeginInfo::default()
					.flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
			)?;
			// The CPU wrote these bytes; order that before the card reads them.
			device.cmd_pipeline_barrier(
				cmd.list,
				vk::PipelineStageFlags::HOST,
				vk::PipelineStageFlags::TRANSFER,
				vk::DependencyFlags::empty(),
				&[],
				&[],
				&[vk::ImageMemoryBarrier::default()
					.src_access_mask(vk::AccessFlags::HOST_WRITE)
					.dst_access_mask(vk::AccessFlags::TRANSFER_READ)
					.old_layout(vk::ImageLayout::GENERAL)
					.new_layout(vk::ImageLayout::GENERAL)
					.image(self.image)
					.subresource_range(vk::ImageSubresourceRange {
						aspect_mask: vk::ImageAspectFlags::COLOR,
						base_mip_level: 0,
						level_count: 1,
						base_array_layer: 0,
						layer_count: 1,
					})],
			);
			device.cmd_copy_image_to_buffer(
				cmd.list,
				self.image,
				vk::ImageLayout::GENERAL,
				buffer,
				&[region],
			);
			device.end_command_buffer(cmd.list)?;
		}
		self.gpu.submit_and_wait(&[cmd.list])?;
		let out = unsafe { std::slice::from_raw_parts(mapped as *const u32, bytes / 4) }.to_vec();
		unsafe {
			self.gpu.device().destroy_command_pool(cmd.pool, None);
			device.unmap_memory(memory);
			device.destroy_buffer(buffer, None);
			device.free_memory(memory, None);
		}
		Ok(out)
	}
}

impl Drop for Texture<'_> {
	fn drop(&mut self) {
		unsafe {
			self.gpu.device().destroy_image_view(self.view, None);
			self.gpu.device().destroy_image(self.image, None);
		}
	}
}

/// A transient command buffer and the pool it came from.
pub(crate) struct Cmd {
	pool: vk::CommandPool,
	list: vk::CommandBuffer,
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The proof, as a test: memory we allocated, written by the CPU, read by the card with no
	/// upload anywhere in between. Gated on `KAI_GPU=1` because it needs the card - a test that
	/// takes VRAM from a play session is worse than a skipped one.
	#[test]
	#[ignore = "needs the card; run with KAI_GPU=1 when the owner is not playing"]
	fn card_reads_our_memory_with_no_upload() {
		let side = 64u32;
		let words = (side * side) as usize;
		let gpu = Gpu::open().expect("open the device");
		let pool = Pool::map(words * 4, Default::default()).expect("map the pool");
		let want: Vec<u32> = (0..words as u64).map(|i| (i * 2654435761 + 7) as u32).collect();
		unsafe {
			std::slice::from_raw_parts_mut(pool.host_pointer() as *mut u32, words)
				.copy_from_slice(&want);
		}
		let mem = unsafe { gpu.import(&pool, 0, pool.len()) }.expect("import our own address");
		let tex = Texture::over(&gpu, &mem, side, side).expect("a texture over it");
		let got = tex.read_back().expect("copy it out");
		let wrong = got.iter().zip(&want).filter(|(a, b)| a != b).count();
		eprintln!(
			"{}: {} words, {} wrong, memory type #{}",
			gpu.name(),
			words,
			wrong,
			mem.type_index()
		);
		assert_eq!(wrong, 0, "the card did not read what the CPU wrote");
	}

	#[test]
	fn errors_say_which_thing_failed() {
		assert!(Error::NoImport.to_string().contains("refused"));
		assert!(Error::NoMemoryType.to_string().contains("memory type"));
	}
}
