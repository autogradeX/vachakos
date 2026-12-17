//! The microphone for push to talk: waveIn at the brain's format (PCM16,
//! 24 kHz, mono; Windows converts from whatever the device records). Full
//! buffers come back to the app window as `MM_WIM_DATA` messages.

use windows::Win32::Foundation::HWND;
use windows::Win32::Media::Audio::{
    CALLBACK_WINDOW, HWAVEIN, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, waveInAddBuffer, waveInClose,
    waveInOpen, waveInPrepareHeader, waveInReset, waveInStart, waveInUnprepareHeader,
};

use crate::audio::{BITS, CHANNELS, CHUNK_BYTES, SAMPLE_RATE};

/// Posted to the window for every returned buffer; `lparam` is its WAVEHDR.
pub const MM_WIM_DATA: u32 = 0x3C0;
const BUFFERS: usize = 4;
const HDR_SIZE: u32 = std::mem::size_of::<WAVEHDR>() as u32;

struct Buffer {
    hdr: WAVEHDR,
    // The header points into this; boxed so neither moves.
    _data: Box<[u8; CHUNK_BYTES]>,
}

pub struct Mic {
    handle: HWAVEIN,
    // Boxed: the driver keeps a pointer to each header, so none may move
    // when the list grows.
    #[allow(clippy::vec_box)]
    buffers: Vec<Box<Buffer>>,
    /// Buffers the driver still holds.
    queued: usize,
    recording: bool,
}

fn check(code: u32, what: &str) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!(
            "microphone: {what} failed (code {code}). Check Settings > Privacy & security > Microphone."
        ))
    }
}

impl Mic {
    /// Open the default microphone and start recording.
    pub fn start(window: HWND) -> Result<Mic, String> {
        let block = CHANNELS * BITS / 8;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * block as u32,
            nBlockAlign: block,
            wBitsPerSample: BITS,
            cbSize: 0,
        };
        let mut handle = HWAVEIN::default();
        // SAFETY: the format outlives the call; buffers are boxed and live in
        // `Mic` until the driver has returned every one of them.
        unsafe {
            check(
                waveInOpen(
                    Some(&mut handle),
                    WAVE_MAPPER,
                    &format,
                    Some(window.0 as usize),
                    Some(0),
                    CALLBACK_WINDOW,
                ),
                "opening it",
            )?;
            let mut mic = Mic {
                handle,
                buffers: Vec::new(),
                queued: 0,
                recording: true,
            };
            for _ in 0..BUFFERS {
                let mut data = Box::new([0u8; CHUNK_BYTES]);
                let mut b = Box::new(Buffer {
                    hdr: WAVEHDR {
                        lpData: windows::core::PSTR(data.as_mut_ptr()),
                        dwBufferLength: CHUNK_BYTES as u32,
                        ..Default::default()
                    },
                    _data: data,
                });
                check(waveInPrepareHeader(handle, &mut b.hdr, HDR_SIZE), "preparing a buffer")?;
                check(waveInAddBuffer(handle, &mut b.hdr, HDR_SIZE), "queueing a buffer")?;
                mic.queued += 1;
                mic.buffers.push(b);
            }
            check(waveInStart(handle), "starting it")?;
            Ok(mic)
        }
    }

    /// One `MM_WIM_DATA`: the recorded bytes, and whether the microphone is
    /// finished (every buffer is back after [`Mic::finish`]). A header that
    /// is not ours is ignored.
    pub fn on_data(&mut self, hdr: *mut WAVEHDR) -> (Vec<u8>, bool) {
        let Some(b) = self
            .buffers
            .iter_mut()
            .find(|b| std::ptr::eq(&b.hdr as *const WAVEHDR, hdr as *const WAVEHDR))
        else {
            return (Vec::new(), false);
        };
        let n = (b.hdr.dwBytesRecorded as usize).min(CHUNK_BYTES);
        let pcm = b._data[..n - n % 2].to_vec();
        self.queued = self.queued.saturating_sub(1);
        if self.recording {
            b.hdr.dwBytesRecorded = 0;
            // SAFETY: our own prepared header, back from the driver.
            if unsafe { waveInAddBuffer(self.handle, &mut b.hdr, HDR_SIZE) } == 0 {
                self.queued += 1;
            }
        }
        (pcm, !self.recording && self.queued == 0)
    }

    /// The talk key was released: the driver hands back every buffer,
    /// including the one it was filling, then `on_data` reports the end.
    /// Returns true when nothing is left to wait for.
    pub fn finish(&mut self) -> bool {
        self.recording = false;
        // SAFETY: our own open device.
        unsafe {
            let _ = waveInReset(self.handle);
        }
        self.queued == 0
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        // SAFETY: reset returns every buffer before they are unprepared and
        // the device is closed; the boxes are freed only after that.
        unsafe {
            let _ = waveInReset(self.handle);
            for b in &mut self.buffers {
                let _ = waveInUnprepareHeader(self.handle, &mut b.hdr, HDR_SIZE);
            }
            let _ = waveInClose(self.handle);
        }
    }
}
