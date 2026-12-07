use std::collections::VecDeque;
use windows::{core::Result, Win32::Media::MediaFoundation::*};

struct Request {
    time: i64,
    pts: i64,
    frame: u64,
    accepted: bool,
}

pub struct Keys {
    api: ICodecAPI,
    inputs: VecDeque<(i64, u64)>,
    requests: VecDeque<Request>,
    next_pts: i64,
    first_output: bool,
    gop: u32,
}

impl Keys {
    pub fn new(api: ICodecAPI, gop: u32) -> Self {
        Self {
            api,
            inputs: VecDeque::new(),
            requests: VecDeque::new(),
            next_pts: 2_500_000,
            first_output: true,
            gop,
        }
    }

    pub unsafe fn before_input(&mut self, pts: i64, frame: u64) -> Result<()> {
        self.inputs.push_back((pts, frame));
        if frame == 0 {
            let gop = self
                .api
                .GetValue(&CODECAPI_AVEncMPVGOPSize)
                .and_then(|v| u32::try_from(&v));
            println!(
                "key_probe long_gop_requested={} streaming_readback={gop:?}",
                self.gop
            );
        }
        if pts >= self.next_pts {
            let boundary = self.next_pts;
            self.next_pts = if boundary == 2_500_000 {
                5_000_000
            } else {
                boundary + 10_000_000
            };
            let time = crate::stats::qpc_hns()?;
            let set = self
                .api
                .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into());
            println!("key_request boundary_hns={boundary} input_pts={pts} input_frame={frame} request_qpc_hns={time} result={set:?}");
            self.requests.push_back(Request {
                time,
                pts,
                frame,
                accepted: set.is_ok(),
            });
        }
        Ok(())
    }

    pub unsafe fn output(&mut self, sample: &IMFSample) -> Result<()> {
        let time = crate::stats::qpc_hns()?;
        let pts = sample.GetSampleTime()?;
        let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let frame = self
            .inputs
            .iter()
            .position(|(input, _)| *input == pts)
            .and_then(|i| self.inputs.remove(i))
            .map(|(_, frame)| frame);
        if self.first_output {
            println!("first_output_qpc_hns={time} pts={pts} key={key}");
            self.first_output = false;
        }
        if key {
            println!("key_output frame={frame:?} pts={pts} qpc_hns={time}");
        }
        if let (Some(frame), Some(request)) = (frame, self.requests.front()) {
            if pts >= request.pts
                && (key || frame - request.frame > 2 || time - request.time > 500_000)
            {
                let latency_ms = (time - request.time) as f64 / 10_000.;
                let pictures = frame - request.frame;
                println!("key_result request_frame={} output_frame={frame} output_pts={pts} clean_point={key} accepted={} pictures={pictures} latency_ms={latency_ms:.3} pass={}",
                    request.frame, request.accepted, key && request.accepted && pictures <= 2 && latency_ms <= 50.);
                self.requests.pop_front();
            }
        }
        Ok(())
    }

    pub fn finish(&self) {
        for request in &self.requests {
            println!(
                "key_result request_frame={} no_matching_output=true pass=false",
                request.frame
            );
        }
    }
}
