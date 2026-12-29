//! Microphone and playback. A dictation listens through an audio queue, replies and hands-free use AVAudioEngine.

use std::{
    cell::Cell,
    ffi::c_void,
    ptr::{NonNull, null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
};

use block2::RcBlock;
use objc2::{AnyThread, rc::Retained};
use objc2_audio_toolbox::{
    AudioQueueAllocateBuffer, AudioQueueBufferRef, AudioQueueDispose, AudioQueueEnqueueBuffer, AudioQueueNewInput, AudioQueueRef,
    AudioQueueSetProperty, AudioQueueStart, AudioQueueStop, kAudioQueueProperty_CurrentDevice,
};
use objc2_avf_audio::{
    AVAudioBuffer, AVAudioConverter, AVAudioConverterInputStatus, AVAudioConverterOutputStatus, AVAudioEngine, AVAudioFormat,
    AVAudioPCMBuffer, AVAudioPlayerNode, AVAudioPlayerNodeCompletionCallbackType, AVAudioTime,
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

use crate::audio::{FIRST, Line, Outcome, PIECE, Sink};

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

fn mono(rate: f64) -> Retained<AVAudioFormat> {
    // SAFETY: a plain initialiser. It fails only for more than two channels.
    unsafe { AVAudioFormat::initStandardFormatWithSampleRate_channels(AVAudioFormat::alloc(), rate, 1) }.expect("mono format")
}

fn buffer(format: &AVAudioFormat, frames: u32) -> Outcome<Retained<AVAudioPCMBuffer>> {
    // SAFETY: the format is PCM, which this initialiser asks for.
    unsafe { AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(AVAudioPCMBuffer::alloc(), format, frames) }
        .ok_or("No audio buffer".into())
}

fn describe(error: Retained<objc2_foundation::NSError>) -> String {
    format!("Audio setup {}", error.code())
}

/// Hands-free: the microphone and the replies share one engine, so voice processing can take the replies out of what
/// the microphone hears.
pub struct Talk {
    engine: Retained<AVAudioEngine>,
    pub player: Player,
}

impl Talk {
    pub fn open(sink: Sink) -> Outcome<Self> {
        // SAFETY: ordinary engine calls on the main thread. The tap block owns everything it uses, and AVFAudio
        // calls it for one buffer at a time.
        unsafe {
            let engine = AVAudioEngine::new();
            let input = engine.inputNode();
            input.setVoiceProcessingEnabled_error(true).map_err(describe)?;
            let hardware = engine.outputNode().inputFormatForBus(0);
            if hardware.sampleRate() <= 0.0 {
                return Err("No audio output".into());
            }
            engine.connect_to_format(&engine.mainMixerNode(), &engine.outputNode(), Some(&hardware));
            let player = Player::attach(engine.clone(), 1.0);
            let from = input.outputFormatForBus(0);
            if from.sampleRate() <= 0.0 || from.channelCount() == 0 {
                return Err("No microphone".into());
            }
            let to = mono(16000.0);
            let converter = AVAudioConverter::initFromFormat_toFormat(AVAudioConverter::alloc(), &from, &to)
                .ok_or("Microphone format not supported")?;
            let ratio = 16000.0 / from.sampleRate();
            let spare = Cell::new(Some(buffer(&to, 8192)?));
            let tap = RcBlock::new(move |heard: NonNull<AVAudioPCMBuffer>, _: NonNull<AVAudioTime>| {
                let needed = (f64::from(heard.as_ref().frameLength()) * ratio) as u32 + 64;
                let out = match spare.take() {
                    Some(out) if out.frameCapacity() >= needed => out,
                    _ => match buffer(&to, needed) {
                        Ok(out) => out,
                        Err(_) => return,
                    },
                };
                let given = Cell::new(false);
                let source = heard.as_ptr().cast::<AVAudioBuffer>();
                let give = RcBlock::new(move |_: u32, status: NonNull<AVAudioConverterInputStatus>| {
                    if given.replace(true) {
                        status.write(AVAudioConverterInputStatus::NoDataNow);
                        return null_mut();
                    }
                    status.write(AVAudioConverterInputStatus::HaveData);
                    source
                });
                let result = converter.convertToBuffer_error_withInputFromBlock(&out, None, RcBlock::as_ptr(&give));
                let frames = out.frameLength() as usize;
                if result != AVAudioConverterOutputStatus::Error && frames > 0 && !out.floatChannelData().is_null() {
                    let samples = (*out.floatChannelData()).as_ptr();
                    sink(std::slice::from_raw_parts(samples, frames));
                }
                spare.set(Some(out));
            });
            input.installTapOnBus_bufferSize_format_block(0, 1024, None, RcBlock::as_ptr(&tap));
            let this = Self { engine, player };
            this.engine.startAndReturnError().map_err(describe)?;
            Ok(this)
        }
    }

    pub fn running(&self) -> bool {
        // SAFETY: reads a property.
        unsafe { self.engine.isRunning() }
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        // SAFETY: the tap was installed in `open`, and removing it lets go of the block.
        unsafe {
            self.engine.inputNode().removeTapOnBus(0);
            self.engine.stop();
        }
    }
}

/// Plays pieces of 44.1 kHz mono audio back to back, so playback can start while the rest is still arriving.
pub struct Player {
    engine: Retained<AVAudioEngine>,
    node: Retained<AVAudioPlayerNode>,
    queued: Arc<AtomicUsize>,
    round: Arc<AtomicU64>, // Goes up at every stop, so late callbacks of the pieces before it do not count.
}

impl Player {
    pub fn new(volume: f32) -> Self {
        // SAFETY: a new engine without a microphone.
        Self::attach(unsafe { AVAudioEngine::new() }, volume)
    }

    fn attach(engine: Retained<AVAudioEngine>, volume: f32) -> Self {
        // SAFETY: the node is attached before it is connected, on an engine that is not running yet.
        let node = unsafe {
            let node = AVAudioPlayerNode::new();
            engine.attachNode(&node);
            engine.mainMixerNode().setOutputVolume(volume);
            engine.connect_to_format(&node, &engine.mainMixerNode(), Some(&mono(44100.0)));
            node
        };
        Self { engine, node, queued: Arc::default(), round: Arc::default() }
    }

    pub fn playing(&self) -> bool {
        self.queued.load(Relaxed) > 0
    }

    /// `done` runs on an audio thread each time a piece has been heard.
    pub fn play(&self, pcm: &[i16], done: impl Fn() + Send + Sync + 'static) -> Outcome {
        let piece = buffer(&mono(44100.0), pcm.len() as u32)?;
        let (queued, round) = (self.queued.clone(), self.round.clone());
        let now = round.load(Relaxed);
        let heard = RcBlock::new(move |_: AVAudioPlayerNodeCompletionCallbackType| {
            if round.load(Relaxed) == now {
                queued.fetch_sub(1, Relaxed);
                done();
            }
        });
        // SAFETY: the buffer has room for every sample, and its length is set before anything reads it.
        unsafe {
            piece.setFrameLength(pcm.len() as u32);
            let samples = std::slice::from_raw_parts_mut((*piece.floatChannelData()).as_ptr(), pcm.len());
            for (out, v) in samples.iter_mut().zip(pcm) {
                *out = f32::from(*v) / 32768.0;
            }
            self.queued.fetch_add(1, Relaxed);
            self.node.scheduleBuffer_completionCallbackType_completionHandler(
                &piece,
                AVAudioPlayerNodeCompletionCallbackType::DataPlayedBack,
                RcBlock::as_ptr(&heard),
            );
        }
        self.resume()
    }

    /// The engine stops by itself when the output device changes.
    pub fn resume(&self) -> Outcome {
        // SAFETY: starting a running engine or node is allowed, but the checks keep it cheap.
        unsafe {
            if !self.engine.isRunning() {
                self.engine.startAndReturnError().map_err(describe)?;
            }
            if !self.node.isPlaying() {
                self.node.play();
            }
        }
        Ok(())
    }

    /// Forgets what is still queued. The engine keeps running when a microphone shares it.
    pub fn clear(&self) {
        self.round.fetch_add(1, Relaxed);
        self.queued.store(0, Relaxed);
        // SAFETY: never called from a completion block, which would wait for itself.
        unsafe { self.node.stop() };
    }

    pub fn stop(&self) {
        self.clear();
        // SAFETY: stopping twice does nothing.
        unsafe { self.engine.stop() };
    }
}
