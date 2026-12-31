// SPDX-License-Identifier: GPL-3.0-only
//! 每块相交显示器独立更新。静止输出复用上一次有效的区域帧。
use super::frame::{self, GrabError, StagingCache};
use super::output::{Frame, HdrOutput, attached_outputs, blit_into};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication;

struct Stream {
    output: HdrOutput,
    dup: IDXGIOutputDuplication,
    staging: StagingCache,
    last: Option<Frame>,
}

pub struct HdrRegionSession {
    streams: Vec<Stream>,
    sdr: Vec<RECT>,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

impl HdrRegionSession {
    pub fn open(x: i32, y: i32, w: u32, h: u32) -> Option<Result<Self, String>> {
        let states = crate::capture::hdr_display::active_display_states();
        if !states.iter().any(|(_, s)| s.hdr_enabled) {
            return None;
        }
        let outputs = match attached_outputs(&states) {
            Ok(o) => o,
            Err(e) => return Some(Err(e)),
        };
        let mut session = Self {
            streams: Vec::new(),
            sdr: Vec::new(),
            x,
            y,
            w,
            h,
        };
        if w == 0 || h == 0 || w.checked_mul(h).and_then(|n| n.checked_mul(4)).is_none() {
            return Some(Err("区域尺寸无效".into()));
        }
        for out in outputs {
            let r = out.rect;
            let area = RECT {
                left: r.left.max(x),
                top: r.top.max(y),
                right: r.right.min(x.saturating_add_unsigned(w)),
                bottom: r.bottom.min(y.saturating_add_unsigned(h)),
            };
            if area.left >= area.right || area.top >= area.bottom {
                continue;
            }
            if !out.color.hdr_enabled {
                session.sdr.push(area);
                continue;
            }
            let opened = HdrOutput::attach(&out).and_then(|mut output| {
                output.area = area;
                let dup = frame::open_duplication(&output)?;
                Ok(Stream {
                    output,
                    dup,
                    staging: StagingCache::default(),
                    last: None,
                })
            });
            match opened {
                Ok(stream) => session.streams.push(stream),
                Err(e) => return Some(Err(e)),
            }
        }
        (!session.streams.is_empty()).then_some(Ok(session))
    }

    pub fn grab(&mut self, need_frame: bool) -> Result<Option<Vec<u8>>, GrabError> {
        self.grab_layers(need_frame, false)
    }

    pub(super) fn grab_layers(&mut self, need_frame: bool, layered: bool) -> Result<Option<Vec<u8>>, GrabError> {
        let mut changed = !self.sdr.is_empty();
        let single = self.streams.len() == 1 && self.sdr.is_empty();
        for stream in &mut self.streams {
            let out = &stream.output;
            if let Some(frame) = frame::acquire(out, &stream.dup, need_frame, Some(&mut stream.staging))? {
                if single && frame.width == self.w && frame.height == self.h {
                    return Ok(Some(frame.rgba));
                }
                stream.last = Some(frame);
                changed = true;
            } else if stream.last.is_none() {
                return Ok(None);
            }
        }
        if !changed {
            return Ok(None);
        }
        let mut rgba = super::init_canvas(self.w, self.h);
        let mut blit = |r: RECT, frame: &Frame| {
            blit_into(&mut rgba, self.w, self.h, r.left - self.x, r.top - self.y, frame).map_err(GrabError::Other)
        };
        for stream in &self.streams {
            if let Some(last) = &stream.last {
                blit(stream.output.area, last)?;
            }
        }
        for &r in &self.sdr {
            let (width, height) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            let shot =
                super::super::capture_region_bitblt(r.left, r.top, width, height, layered).map_err(GrabError::Other)?;
            blit(
                r,
                &Frame {
                    width,
                    height,
                    rgba: shot.rgba,
                },
            )?;
        }
        Ok(Some(rgba))
    }
}
