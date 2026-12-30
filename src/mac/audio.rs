//! The microphone, through an audio queue.

use std::{
    ffi::c_void,
    ptr::{NonNull, null, null_mut},
    sync::{Arc, Mutex},
};

use objc2_audio_toolbox::{
    AudioQueueAllocateBuffer, AudioQueueBufferRef, AudioQueueDispose, AudioQueueEnqueueBuffer, AudioQueueNewInput, AudioQueueRef,
    AudioQueueSetProperty, AudioQueueStart, AudioQueueStop, kAudioQueueProperty_CurrentDevice,
};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress, AudioObjectPropertySelector,
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeAirPlay,
    kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE, kAudioDeviceTransportTypeContinuityCaptureWireless,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
};
use objc2_core_audio_types::{
    AudioStreamBasicDescription, AudioStreamPacketDescription, AudioTimeStamp, kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked,
    kAudioFormatLinearPCM,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_graphics::{CGDisplayIsBuiltin, CGGetOnlineDisplayList};

use crate::audio::{FIRST, Line, Outcome, PIECE};

/// Reads one property of an audio device or of the audio system.
fn read<T>(object: AudioObjectID, what: AudioObjectPropertySelector, given: Option<&CFString>, mut value: T) -> Option<T> {
    let address = AudioObjectPropertyAddress {
        mSelector: what,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let given = given.map(std::ptr::from_ref);
    let (size, given) = given.as_ref().map_or((0, null()), |g| (size_of_val(g) as u32, std::ptr::from_ref(g).cast()));
    let (mut room, out) = (size_of::<T>() as u32, NonNull::from(&mut value).cast());
    // SAFETY: every caller below asks with the type that the property has, and macOS writes no more than that.
    let status =
        unsafe { AudioObjectGetPropertyData(object, NonNull::from(&address), size, given, NonNull::from(&mut room), out) };
    (status == 0).then_some(value)
}

fn read_text(device: AudioObjectID, what: AudioObjectPropertySelector) -> Option<CFRetained<CFString>> {
    let text: *const CFString = read(device, what, None, null())?;
    // SAFETY: both text properties hand over one reference.
    NonNull::new(text.cast_mut()).map(|text| unsafe { CFRetained::from_raw(text) })
}

/// With the lid closed the Mac cuts off its own microphone, and its display is gone from this list.
fn lid_open() -> bool {
    let (mut displays, mut count) = ([0; 16], 0);
    // SAFETY: the list has room for as many as asked for.
    unsafe { CGGetOnlineDisplayList(displays.len() as u32, displays.as_mut_ptr(), &mut count) };
    displays[..count as usize].iter().any(|display| CGDisplayIsBuiltin(*display))
}

pub struct Device {
    uid: CFRetained<CFString>,
    pub name: String,
    pub wireless: bool,
}

impl Device {
    pub fn choose(wireless_too: bool) -> Option<Self> {
        let system = kAudioObjectSystemObject as AudioObjectID;
        let mut device: AudioObjectID = read(system, kAudioHardwarePropertyDefaultInputDevice, None, 0)?;
        #[allow(non_upper_case_globals)]
        let mut wireless = matches!(
            read(device, kAudioDevicePropertyTransportType, None, 0)?,
            kAudioDeviceTransportTypeBluetooth
                | kAudioDeviceTransportTypeBluetoothLE
                | kAudioDeviceTransportTypeAirPlay
                | kAudioDeviceTransportTypeContinuityCaptureWireless
        );
        if wireless && !wireless_too && lid_open() {
            let own = CFString::from_static_str("BuiltInMicrophoneDevice");
            let own = read(system, kAudioHardwarePropertyTranslateUIDToDevice, Some(&own), 0).filter(|own| *own != 0);
            (device, wireless) = own.map_or((device, true), |own| (own, false));
        }
        let name = read_text(device, kAudioObjectPropertyName).map(|name| name.to_string()).unwrap_or_default();
        Some(Self { uid: read_text(device, kAudioDevicePropertyDeviceUID)?, name, wireless })
    }
}

fn good(status: i32) -> Outcome {
    if status == 0 { Ok(()) } else { Err(format!("Audio setup {status}")) }
}

/// An audio queue. Its first sound comes about 0.12 s after opening. AVAudioEngine takes 3 s with AirPods, also when
/// they are already in use.
pub struct Ear {
    queue: AudioQueueRef,
    _line: Arc<Mutex<Line>>, // The queue holds a bare pointer to it.
}

impl Ear {
    pub fn new(device: &Device, line: Arc<Mutex<Line>>) -> Outcome<Self> {
        let bytes = size_of::<f32>() as u32;
        let format = AudioStreamBasicDescription {
            mSampleRate: 16000.0,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: bytes,
            mFramesPerPacket: 1,
            mBytesPerFrame: bytes,
            mChannelsPerFrame: 1,
            mBitsPerChannel: 8 * bytes,
            mReserved: 0,
        };
        let mut queue = null_mut();
        // SAFETY: the line lives longer than the queue, because Drop ends the queue first. Every buffer belongs to the
        // queue and goes with it.
        unsafe {
            let ear = Arc::as_ptr(&line).cast_mut().cast();
            good(AudioQueueNewInput(NonNull::from(&format), Some(hear), ear, None, None, 0, NonNull::from(&mut queue)))?;
            let this = Self { queue, _line: line };
            let device = std::ptr::from_ref::<CFString>(&device.uid);
            let size = size_of_val(&device) as u32;
            good(AudioQueueSetProperty(queue, kAudioQueueProperty_CurrentDevice, NonNull::from(&device).cast(), size))?;
            for samples in [FIRST, PIECE, PIECE, PIECE, PIECE] {
                let mut buffer = null_mut();
                good(AudioQueueAllocateBuffer(queue, samples as u32 * bytes, NonNull::from(&mut buffer)))?;
                good(AudioQueueEnqueueBuffer(queue, buffer, 0, null()))?;
            }
            Ok(this)
        }
    }

    pub fn start(&self) -> Outcome {
        // SAFETY: the queue is alive and has its buffers.
        good(unsafe { AudioQueueStart(self.queue, null()) })
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        // SAFETY: the queue is alive. Stopping hands over what its buffers hold, and both calls return only after the
        // last call of `hear`.
        unsafe {
            AudioQueueStop(self.queue, true);
            AudioQueueDispose(self.queue, true);
        }
    }
}

/// macOS calls this on a thread of the queue for every filled buffer, one at a time.
unsafe extern "C-unwind" fn hear(
    line: *mut c_void,
    queue: AudioQueueRef,
    buffer: AudioQueueBufferRef,
    _: NonNull<AudioTimeStamp>,
    _: u32,
    _: *const AudioStreamPacketDescription,
) {
    // SAFETY: the line outlives the queue, and the buffer holds as many bytes as it says.
    unsafe {
        let (line, full) = (&*line.cast::<Mutex<Line>>(), &*buffer);
        let samples = std::slice::from_raw_parts(full.mAudioData.cast().as_ptr(), full.mAudioDataByteSize as usize / 4);
        line.lock().unwrap().hear(samples);
        // The short first buffer is used once. While the queue stops, this fails and nothing is lost.
        if full.mAudioDataBytesCapacity as usize >= PIECE * 4 {
            AudioQueueEnqueueBuffer(queue, buffer, 0, null());
        }
    }
}
