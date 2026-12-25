"""Temporary: gives a checkout a stand-in for the NVIDIA card and a 4K screen. argv: root, buffers"""
import sys
root, buffers = sys.argv[1], sys.argv[2]
def edit(p, subs):
    s = open(f'{root}/{p}', encoding='utf-8', newline='').read().replace('\r\n', '\n')
    for a, b in subs:
        assert s.count(a) == 1, (p, s.count(a), a)
        s = s.replace(a, b)
    open(f'{root}/{p}', 'w', encoding='utf-8', newline='').write(s)
edit('crates/replayo-app/src/recording_encoder.rs', [
('let result = try_in_child();', '''let result = if std::env::var_os("REPLAYO_FAKE_CARD").is_some() {
                    thread::sleep(std::time::Duration::from_millis(1200));
                    Ok(())
                } else {
                    try_in_child()
                };'''),
('offer_hardware_encoder(open);', '''offer_hardware_encoder(if std::env::var_os("REPLAYO_FAKE_CARD").is_some() { open_fake } else { open });'''),
('trait CardEncoder: Send {', '''struct StandIn {
    buffers: Vec<Vec<u8>>,
    units: Vec<(bool, Vec<u8>)>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    pending: std::collections::VecDeque<u64>,
    count: usize,
}

fn open_fake(width: u32, height: u32, _fps: u32, _kbps: u32) -> Result<Box<dyn VideoEncoder>, String> {
    let path = std::env::var_os("REPLAYO_FAKE_CARD").ok_or("no file")?;
    let stream = std::fs::read(path).map_err(|e| e.to_string())?;
    let (mut units, mut sps, mut pps) = (Vec::new(), Vec::new(), Vec::new());
    for nal in filmcraft_platform::nvenc::annex_b_nals(&stream) {
        match nal[0] & 31 {
            7 => sps = nal.to_vec(),
            8 => pps = nal.to_vec(),
            kind @ (1 | 5) => {
                let mut data = (nal.len() as u32).to_be_bytes().to_vec();
                data.extend_from_slice(nal);
                units.push((kind == 5, data));
            }
            _ => {}
        }
    }
    let bytes = width as usize * height as usize * 3 / 2;
    let buffers = vec![vec![1u8; bytes]; ''' + buffers + '''];
    log::info!("Stand-in for the card: {} pictures, {} buffers", units.len(), buffers.len());
    let card = StandIn { buffers, units, sps, pps, pending: Default::default(), count: 0 };
    Ok(Box::new(CardRecorder::new(card, (width, height), None)))
}

impl StandIn {
    fn read(&mut self) -> Option<Packet> {
        let index = self.pending.pop_front()? as i64;
        let (key, data) = self.units[self.count % self.units.len()].clone();
        self.count += 1;
        Some(Packet { data, key, pts: index, dts: index })
    }
}

impl CardEncoder for StandIn {
    fn encode(&mut self, p: &YuvPlanes, index: u64) -> Result<Vec<Packet>, String> {
        let free = index as usize % self.buffers.len();
        let (luma, chroma) = self.buffers[free].split_at_mut(p.y.len());
        luma.copy_from_slice(&p.y);
        let (u, v) = chroma.split_at_mut(p.u.len());
        u.copy_from_slice(&p.u);
        v.copy_from_slice(&p.v);
        self.pending.push_back(index);
        Ok(if self.pending.len() > IN_FLIGHT { self.read().into_iter().collect() } else { Vec::new() })
    }

    fn flush(&mut self) -> Result<Vec<Packet>, String> {
        Ok(std::iter::from_fn(|| self.read()).collect())
    }

    fn parameter_sets(&self) -> (&[u8], &[u8]) {
        (&self.sps, &self.pps)
    }
}

trait CardEncoder: Send {'''),
])
edit('crates/replayo-capture/src/video_capture.rs', [
('''            let size = (desc.Width, desc.Height);
            self.filling = 1 - self.filling;''', '''            let (w, h) = (desc.Width, desc.Height);
            let big = std::env::var_os("REPLAYO_FAKE_4K").is_some();
            if big {
                desc.Width *= 2;
                desc.Height *= 2;
            }
            let size = (desc.Width, desc.Height);
            self.filling = 1 - self.filling;'''),
('''            unsafe { ctx.CopyResource(&staging.texture, tex) };''', '''            unsafe {
                if big {
                    for (x, y) in [(0, 0), (w, 0), (0, h), (w, h)] {
                        ctx.CopySubresourceRegion(&staging.texture, 0, x, y, 0, tex, 0, None);
                    }
                } else {
                    ctx.CopyResource(&staging.texture, tex)
                }
            };'''),
])
