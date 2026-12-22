//! Short "Done" and "Error" signals.

const RATE: u32 = 44_100;

#[derive(Clone, Copy)]
pub enum Sound {
    Done,
    Error,
}

fn wav(sound: Sound) -> Vec<u8> {
    let (notes, square): (&[f32], _) = match sound {
        Sound::Done => (&[660.0, 880.0], false),
        Sound::Error => (&[220.0, 220.0, 220.0], true),
    };
    let per_note = (RATE / 5) as usize;
    let mut pcm = Vec::with_capacity(notes.len() * per_note * 2);
    for note in notes {
        for i in 0..per_note {
            let t = i as f32 / RATE as f32;
            let wave = (t * note * std::f32::consts::TAU).sin();
            let wave = if square { wave.signum() * 0.5 } else { wave };
            let sample = wave * (-t * 18.0).exp() * 0.5 * i16::MAX as f32;
            pcm.extend_from_slice(&(sample as i16).to_le_bytes());
        }
    }
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(b"\x02\0\x10\0data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(&pcm);
    out
}

pub fn play(sound: Sound) {
    std::thread::spawn(move || {
        let data = wav(sound);
        #[cfg(target_os = "macos")]
        {
            let name = format!("barnacle-{}-{}.wav", std::process::id(), sound as u8);
            let path = std::env::temp_dir().join(name);
            if path.exists() || std::fs::write(&path, data).is_ok() {
                let _ = std::process::Command::new("/usr/bin/afplay").arg(path).status();
            }
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
            // SAFETY: `data` lives until the synchronous playback ends.
            unsafe {
                PlaySoundW(data.as_ptr().cast(), std::ptr::null_mut(), SND_MEMORY | SND_SYNC | SND_NODEFAULT);
            }
        }
        #[cfg(target_os = "linux")]
        drop(data);
    });
}
