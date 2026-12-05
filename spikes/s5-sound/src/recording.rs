use crate::{
    timeline::{qpc_frames, Packet, Timeline, WINDOW},
    AppResult,
};
use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    path::Path,
};

pub struct Recording {
    file: File,
    timeline: Timeline,
    origin: u64,
    limit: usize,
    pub cursor: usize,
    pub leading: usize,
    pub gaps: usize,
    pub overlaps: usize,
    pub unobserved: usize,
    pub reanchors: usize,
    first: bool,
    checkpoint: usize,
}

impl Recording {
    pub fn open_wav(path: &Path) -> io::Result<File> {
        let mut file = File::create(path)?;
        // PCM, two channels, 48 kHz, signed 16-bit little endian.
        file.write_all(b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0")?;
        file.write_all(&48000u32.to_le_bytes())?;
        file.write_all(&192000u32.to_le_bytes())?;
        file.write_all(b"\x04\0\x10\0data\0\0\0\0")?;
        Ok(file)
    }

    pub fn new(file: File, origin: u64, frames: usize, process: bool) -> Self {
        Self {
            file,
            timeline: Timeline::new(origin, process),
            origin,
            limit: frames,
            cursor: 0,
            leading: 0,
            gaps: 0,
            overlaps: 0,
            unobserved: 0,
            reanchors: 0,
            first: true,
            checkpoint: 0,
        }
    }

    pub fn push(&mut self, packet: Packet) -> AppResult<()> {
        if let Some((_, qpc)) = packet.stamp {
            let time = qpc_frames(i128::from(qpc) - i128::from(self.origin));
            if time < -96_000 || time > self.limit as i128 + 96_000 {
                return Err("packet timestamp outside recording window".into());
            }
        }
        self.timeline.push(packet);
        if self.timeline.pending.len() == WINDOW {
            if let Err(err) = self.write_packet() {
                // The output prefix ends here. Later packets must not be
                // appended after a bad position or a partly failed file write.
                self.timeline.pending.clear();
                return Err(err);
            }
        }
        Ok(())
    }

    fn zeros(&mut self, mut frames: usize) -> io::Result<()> {
        const ZERO: [u8; 16384] = [0; 16384];
        while frames > 0 {
            let n = frames.min(ZERO.len() / 4);
            self.file.write_all(&ZERO[..4 * n])?;
            self.cursor += n;
            frames -= n;
        }
        Ok(())
    }

    fn write_packet(&mut self) -> AppResult<()> {
        let (packet, target, changed) = self.timeline.pop(self.cursor, self.limit)?;
        let begin = target.clamp(0, self.limit as i128) as usize;
        let end = (target + i128::from(packet.frames)).clamp(0, self.limit as i128) as usize;
        let gap = begin.saturating_sub(self.cursor);
        if self.first {
            self.leading = gap;
        } else if changed {
            self.unobserved += gap;
        } else {
            self.gaps += gap;
        }
        self.first = false;
        self.reanchors += usize::from(changed);
        self.overlaps += end.min(self.cursor).saturating_sub(begin);
        self.zeros(gap)?;
        let count = end.saturating_sub(self.cursor);
        if count > 0 {
            if packet.pcm.is_empty() {
                self.zeros(count)?;
            } else {
                let skip = (self.cursor as i128 - target) as usize;
                self.file
                    .write_all(&packet.pcm[skip * 4..(skip + count) * 4])?;
                self.cursor += count;
            }
        }
        if self.cursor - self.checkpoint >= 48_000 {
            self.header()?;
        }
        Ok(())
    }

    fn header(&mut self) -> io::Result<()> {
        let bytes = (self.cursor * 4) as u32;
        // Remove a possible partial write after an I/O error.
        self.file.set_len(44 + u64::from(bytes))?;
        self.file.seek(SeekFrom::Start(4))?;
        self.file.write_all(&(bytes + 36).to_le_bytes())?;
        self.file.seek(SeekFrom::Start(40))?;
        self.file.write_all(&bytes.to_le_bytes())?;
        self.file.seek(SeekFrom::End(0))?;
        self.file.flush()?;
        self.checkpoint = self.cursor;
        Ok(())
    }

    // Every capture exit, including GetBuffer/ReleaseBuffer/Stop errors, drains
    // the accepted prefix and finalizes its header. Pad only a successful capture.
    pub fn finish(&mut self, capture: AppResult<()>) -> AppResult<usize> {
        let result = (|| -> AppResult<usize> {
            while !self.timeline.pending.is_empty() {
                self.write_packet()?;
            }
            capture?;
            let trailing = self.limit - self.cursor;
            self.zeros(trailing)?;
            Ok(trailing)
        })();
        self.header()?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};
    use windows::{core::Error, Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED};

    fn recording(name: &str) -> (PathBuf, Recording) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-{name}-{}.wav", std::process::id()));
        let file = Recording::open_wav(&path).unwrap();
        let rec = Recording::new(file, 0, 192_000, false);
        (path, rec)
    }

    fn packet(i: u64) -> Packet {
        Packet {
            frames: 480,
            after_break: false,
            stamp: Some((i * 480, i * 100_000)),
            pcm: vec![1 + (i % 250) as u8; 480 * 4],
        }
    }

    fn check_partial(path: &Path, rec: Recording, packets: usize) {
        drop(rec);
        let bytes = fs::read(path).unwrap();
        assert_eq!(bytes.len(), 44 + packets * 480 * 4);
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize,
            bytes.len() - 8
        );
        assert_eq!(
            u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize,
            bytes.len() - 44
        );
        for (i, chunk) in bytes[44..].chunks_exact(480 * 4).enumerate() {
            assert_eq!(chunk, packet(i as u64).pcm);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn invalidation_finalizes_streamed_audio_and_pending_packets() {
        let (path, mut rec) = recording("invalidation");
        for i in 0..125 {
            rec.push(packet(i)).unwrap();
        }
        let live = fs::read(&path).unwrap();
        assert!(live.len() > 44 + 48_000 * 4);
        assert_eq!(
            u32::from_le_bytes(live[40..44].try_into().unwrap()),
            48_000 * 4
        );
        let invalidated = Error::from_hresult(AUDCLNT_E_DEVICE_INVALIDATED);
        assert!(rec.finish(Err(invalidated.into())).is_err());
        check_partial(&path, rec, 125);
    }

    #[test]
    fn out_of_range_timestamp_drains_preceding_audio() {
        let (path, mut rec) = recording("qpc-range");
        for i in 0..12 {
            rec.push(packet(i)).unwrap();
        }
        let mut bad = packet(12);
        bad.stamp = Some((5760, u64::MAX));
        let err = rec.push(bad).unwrap_err();
        assert!(rec.finish(Err(err)).is_err());
        check_partial(&path, rec, 12);
    }

    #[test]
    fn out_of_range_device_position_ends_the_wav_at_the_last_good_packet() {
        let (path, mut rec) = recording("device-range");
        for i in 0..50 {
            rec.push(packet(i)).unwrap();
        }
        let mut bad = packet(50);
        bad.stamp = Some((u64::MAX, 5_000_000));
        rec.push(bad).unwrap();
        let err = (51..80).find_map(|i| rec.push(packet(i)).err()).unwrap();
        assert!(rec.finish(Err(err)).is_err());
        check_partial(&path, rec, 50);
    }
}
