use fuze_contract::Slot;
use image::{imageops::FilterType, RgbImage};
use ort::{
    execution_providers::DirectMLExecutionProvider,
    session::Session,
    value::{Tensor, TensorRef},
};
use serde::Serialize;
use std::{collections::HashMap, path::Path, time::Instant};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub fn failure_category(
    error: &(dyn std::error::Error + 'static),
) -> fuze_contract::wire::InferenceFailure {
    use fuze_contract::wire::InferenceFailure as F;
    if error.downcast_ref::<ort::Error>().is_some() {
        return F::Execution;
    }
    match error.to_string().as_str() {
        "invalid-prepared-input"
        | "title-exceeds-fixed-width"
        | "invalid-title-buffer"
        | "invalid-roi-buffer" => F::Input,
        "invalid-output-shape" => F::OutputShape,
        "invalid-output-value" => F::OutputValue,
        _ => F::Unknown,
    }
}
pub mod backend;
pub mod icon_encoder;
pub mod icon_fingerprint;
mod metrics;
pub mod reuse;
pub mod selection;
mod title_matcher;
use backend::Backend;
pub struct PreparedTitle {
    pub width: usize,
    pub data: Vec<f32>,
}
pub struct Recognizer {
    session: Session,
    dictionary: Vec<String>,
    catalog: title_matcher::Matcher,
    id_names: HashMap<u32, String>,
    fixed_width: Option<usize>,
    warmed: bool,
    #[cfg(windows)]
    pub adapter: Option<fuze_capture::adapter::Adapter>,
}
#[derive(Serialize)]
pub struct FrameResult {
    pub slots: fuze_contract::CardSlots<Slot>,
    pub title_kind: fuze_contract::wire::TitleKind,
    pub title_reads: fuze_contract::CardSlots<fuze_contract::wire::TitleRead>,
    pub elapsed_ms: f64,
    pub selection_confirmed: bool,
}

// Locate one title line inside the legacy title envelope, without another inference or
// full-screen text fallback. The larger glyph band wins over the small category label.
// Only the three title crops are scanned; preserve card order and glyph aspect ratio.
fn erase_persistent_frame_columns(crop: &mut RgbImage) {
    let (w, h) = crop.dimensions();
    if w < 16 || h < 8 {
        return;
    }
    let edge = w * 8 / 100;
    for x in edge..w - edge {
        let bright = (0..h)
            .filter(|&y| {
                let p = crop.get_pixel(x, y);
                p[0] >= 160 && p[1] >= 160 && p[2] >= 130
            })
            .count() as u32;
        if bright >= h * 4 / 5 {
            for y in 0..h {
                crop.put_pixel(x, y, image::Rgb([0, 0, 0]));
            }
        }
    }
}

fn trim_title_padding(mut crop: RgbImage) -> RgbImage {
    // Card borders can stay bright for every row and masquerade as a full-height title band.
    erase_persistent_frame_columns(&mut crop);
    let (w, h) = crop.dimensions();
    let (top, bottom) = trim_title_rows(&crop);
    let height = bottom - top;
    let edge = w * 8 / 100;
    let mut first = w;
    let mut last = 0;
    for x in edge..w - edge {
        let bright = (top..bottom)
            .filter(|&y| {
                let p = crop.get_pixel(x, y);
                p[0] >= 160 && p[1] >= 160 && p[2] >= 130
            })
            .count() as u32;
        if bright >= 3 && bright < height * 85 / 100 {
            first = first.min(x);
            last = last.max(x);
        }
    }
    let (left, right) = if first < last && last - first >= 12 {
        (
            first.saturating_sub(height / 2),
            (last + 1 + height / 2).min(w),
        )
    } else {
        (0, w)
    };
    if (left, top, right, bottom) == (0, 0, w, h) {
        crop
    } else {
        image::imageops::crop_imm(&crop, left, top, right - left, height).to_image()
    }
}

fn trim_title_rows(crop: &RgbImage) -> (u32, u32) {
    let (w, h) = crop.dimensions();
    let edge = w * 8 / 100;
    let inner = w - edge * 2;
    let gap = (h / 50).max(1);
    let mut bands = Vec::new();
    let mut start = None;
    let mut last = 0;
    for y in 0..h {
        let count = (edge..w - edge)
            .filter(|&x| {
                let p = crop.get_pixel(x, y);
                p[0] >= 160 && p[1] >= 160 && p[2] >= 130
            })
            .count() as u32;
        let active = count >= (w / 100).max(3) && count < inner * 70 / 100;
        if active {
            start.get_or_insert(y);
            last = y;
        } else if start.is_some() && y > last + gap {
            bands.push((start.take().unwrap(), last + 1));
        }
    }
    if let Some(start) = start {
        bands.push((start, last + 1));
    }
    let band = bands
        .into_iter()
        .filter(|(top, bottom)| bottom - top >= (h / 30).max(3) && bottom - top <= h * 3 / 4)
        .max_by_key(|(top, bottom)| {
            (bottom - top) as i64 * 100 - ((top + bottom) as i64 - h as i64).abs()
        });
    if let Some((top, bottom)) = band {
        let padding = ((bottom - top) / 3).max(2);
        (top.saturating_sub(padding), (bottom + padding).min(h))
    } else {
        (0, h)
    }
}

pub fn decode_ctc(values: &[f32], classes: usize, dictionary: &[String]) -> Result<(String, f32)> {
    if classes < 2 || classes != dictionary.len() || values.len() % classes != 0 {
        return Err("invalid-output-shape".into());
    }
    let mut text = String::new();
    let mut score = 0.0;
    let mut count = 0;
    let mut last = 0;
    for row in values.chunks_exact(classes) {
        if row.iter().any(|v| !v.is_finite()) {
            return Err("invalid-output-value".into());
        }
        let (index, value) = row
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        if index != 0 && index != last {
            text.push_str(&dictionary[index]);
            score += value;
            count += 1;
        }
        last = index;
    }
    Ok((text, if count > 0 { score / count as f32 } else { 0.0 }))
}
/// Count physical CPU cores (borrowing FPW's RelationProcessorCore query) so ONNX
/// CPU inference does not oversubscribe SMT hyperthreads on hybrid or desktop CPUs.
fn physical_cpu_cores() -> usize {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetLogicalProcessorInformationEx(
                relationship: i32,
                buffer: *mut u8,
                returned_length: *mut u32,
            ) -> i32;
        }
        const RELATION_PROCESSOR_CORE: i32 = 0;
        let mut len: u32 = 0;
        unsafe {
            GetLogicalProcessorInformationEx(
                RELATION_PROCESSOR_CORE,
                std::ptr::null_mut(),
                &mut len,
            );
        }
        if len >= 8 && len <= 1024 * 1024 {
            let mut buf = vec![0u8; len as usize];
            let ok = unsafe {
                GetLogicalProcessorInformationEx(
                    RELATION_PROCESSOR_CORE,
                    buf.as_mut_ptr(),
                    &mut len,
                )
            };
            if ok != 0 {
                let mut offset = 0usize;
                let mut cores = 0usize;
                let limit = (len as usize).min(buf.len());
                while offset + 8 <= limit {
                    let size = u32::from_ne_bytes(
                        buf[offset + 4..offset + 8].try_into().unwrap_or([0; 4]),
                    ) as usize;
                    if size < 8 || offset + size > limit {
                        break;
                    }
                    cores += 1;
                    offset += size;
                }
                if cores > 0 {
                    return cores;
                }
            }
        }
    }
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).max(1))
        .unwrap_or(2)
}

#[cfg(test)]
#[test]
fn physical_cpu_cores_returns_positive_count() {
    assert!(physical_cpu_cores() >= 1);
}

impl Recognizer {
    pub fn new(
        model: &Path,
        dictionary: Vec<String>,
        catalog: HashMap<String, u32>,
    ) -> Result<Self> {
        Self::with_backend(model, dictionary, catalog, Backend::Cpu)
    }
    pub fn with_backend(
        model: &Path,
        dictionary: Vec<String>,
        catalog: HashMap<String, u32>,
        backend: Backend,
    ) -> Result<Self> {
        Self::build(model, dictionary, catalog, backend, None)
    }
    fn build(
        model: &Path,
        dictionary: Vec<String>,
        catalog: HashMap<String, u32>,
        backend: Backend,
        profile: Option<&Path>,
    ) -> Result<Self> {
        if dictionary.len() < 2 || dictionary.len() > 20000 || catalog.len() > 10000 {
            return Err("invalid-dictionary".into());
        }
        let intra_threads = if backend == Backend::Cpu {
            physical_cpu_cores().clamp(2, 4)
        } else {
            1
        };
        let mut builder = Session::builder()?
            .with_intra_threads(intra_threads)?
            .with_inter_threads(1)?
            .with_parallel_execution(false)?
            .with_config_entry("session.intra_op.allow_spinning", "0")?
            .with_config_entry("session.inter_op.allow_spinning", "0")?;
        // Offline A/B switch; stable application does not import this prototype.
        let sizing = std::env::var("FUZE_RUST_DML_SHAPE").unwrap_or_else(|_| "fixed512".into());
        if !["dynamic", "padded512", "fixed512"].contains(&sizing.as_str()) {
            return Err("invalid-shape-mode".into());
        }
        let fixed_width = (backend != Backend::Cpu && sizing != "dynamic").then_some(512);
        #[cfg(windows)]
        let adapter = if backend != Backend::Cpu {
            Some(
                fuze_capture::adapter::enumerate()?
                    .into_iter()
                    .find(|a| a.index == 0 && !a.software)
                    .ok_or("hardware-adapter-unavailable")?,
            )
        } else {
            None
        };
        if backend != Backend::Cpu {
            builder = builder
                .with_memory_pattern(false)?
                .with_execution_providers([DirectMLExecutionProvider::default()
                    .with_device_id(0)
                    .build()
                    .error_on_failure()])?;
            if sizing == "fixed512" {
                builder = builder
                    .with_dimension_override("DynamicDimension.0", 1)?
                    .with_dimension_override("DynamicDimension.1", 512)?;
            }
        }
        if backend == Backend::DirectMlStrict {
            builder = builder.with_config_entry("session.disable_cpu_ep_fallback", "1")?;
        }
        if let Some(file) = profile {
            builder = builder.with_profiling(file)?;
        }
        let session = builder.commit_from_file(model)?;
        if backend != Backend::Cpu
            && sizing == "fixed512"
            && !session
                .inputs
                .first()
                .and_then(|v| v.input_type.tensor_shape())
                .is_some_and(|shape| **shape == [1, 3, 48, 512])
        {
            return Err("static-input-shape-not-applied".into());
        }
        let mut id_names = HashMap::with_capacity(catalog.len());
        let mut entries: Vec<(&String, &u32)> = catalog.iter().collect();
        entries.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(b.0)));
        for (name, &id) in entries {
            id_names.entry(id).or_insert_with(|| name.clone());
        }
        Ok(Self {
            session,
            dictionary,
            catalog: title_matcher::Matcher::new(catalog),
            id_names,
            fixed_width,
            warmed: false,
            #[cfg(windows)]
            adapter,
        })
    }
    // Explicit offline audit only, separate from all timing sessions. No per-frame profiling.
    pub fn audit_provider(
        model: &Path,
        dictionary: Vec<String>,
        catalog: HashMap<String, u32>,
        directory: &Path,
    ) -> Result<serde_json::Value> {
        std::fs::create_dir_all(directory)?;
        let prefix = directory.join(format!("provider-audit-{}", std::process::id()));
        let mut engine = Self::build(model, dictionary, catalog, Backend::DirectMl, Some(&prefix))?;
        engine.warm_up()?;
        let file = engine.session.end_profiling()?;
        if std::fs::metadata(&file)?.len() > 8 * 1024 * 1024 {
            return Err("profile-too-large".into());
        }
        let events: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(file)?)?;
        let (mut dml, mut cpu, mut other) = (0u64, 0u64, 0u64);
        let (mut dml_us, mut cpu_us) = (0.0, 0.0);
        for event in events {
            let duration = event["dur"].as_f64().unwrap_or(0.0);
            match event["args"]["provider"].as_str() {
                Some("DmlExecutionProvider") => {
                    dml += 1;
                    dml_us += duration;
                }
                Some("CPUExecutionProvider") => {
                    cpu += 1;
                    cpu_us += duration;
                }
                Some(_) => other += 1,
                None => {}
            }
        }
        Ok(
            serde_json::json!({"dml_events":dml,"cpu_events":cpu,"other_provider_events":other,"dml_event_us":dml_us,"cpu_event_us":cpu_us,"dml_execution_observed":dml>0}),
        )
    }
    pub fn warm_up(&mut self) -> Result<()> {
        if self.warmed {
            return Ok(());
        }
        let width = self.fixed_width.unwrap_or(256);
        // The second run also completes deferred GPU preparation before the first real frame.
        for _ in 0..if self.fixed_width.is_some() { 2 } else { 1 } {
            let tensor = Tensor::from_array(([1usize, 3, 48, width], vec![0f32; 3 * 48 * width]))?;
            self.session.run(ort::inputs![tensor])?;
        }
        self.warmed = true;
        Ok(())
    }
    fn prepare_crop(crop: RgbImage, fixed_width: Option<usize>) -> PreparedTitle {
        let natural_width =
            ((crop.width() as f64 * 48.0 / crop.height() as f64).round() as usize).max(16);
        let (width, height) = match fixed_width {
            Some(max_width) if natural_width > max_width => {
                let height = (crop.height() as usize * max_width / crop.width() as usize).max(1);
                (max_width, height)
            }
            _ => (natural_width.min(1024), 48),
        };
        let resized =
            image::imageops::resize(&crop, width as u32, height as u32, FilterType::Triangle);
        let stride = fixed_width.unwrap_or(width);
        let top = (48 - height) / 2;
        let plane = stride * 48;
        let mut input = vec![0f32; 3 * plane];
        for (y, row) in resized.rows().enumerate() {
            let offset = (top + y) * stride;
            for (x, p) in row.enumerate() {
                for c in 0..3 {
                    input[c * plane + offset + x] = p[c] as f32 / 127.5 - 1.0;
                }
            }
        }
        PreparedTitle {
            width: stride,
            data: input,
        }
    }
    pub fn infer_prepared(
        &mut self,
        input: &PreparedTitle,
    ) -> Result<(Option<u32>, f64, Option<f64>)> {
        let cpu = metrics::cpu_ms();
        let started = Instant::now();
        let padded = pad_input(input, self.fixed_width)?;
        let input = padded.as_ref().unwrap_or(input);
        let tensor =
            TensorRef::from_array_view(([1usize, 3, 48, input.width], input.data.as_slice()))
                .map_err(|_| "invalid-prepared-input")?;
        let result = self.session.run(ort::inputs![tensor])?;
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        let cpu_elapsed = metrics::cpu_ms().zip(cpu).map(|(end, start)| end - start);
        let (shape, values) = result[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| "invalid-output-shape")?;
        if shape.len() != 3 || shape[0] != 1 {
            return Err("invalid-output-shape".into());
        }
        let (name, confidence) = decode_ctc(values, shape[2] as usize, &self.dictionary)?;
        Ok((
            match self.catalog.read(&name, confidence).0 {
                Slot::Known { id, .. } => Some(id),
                Slot::Unreadable => None,
            },
            elapsed,
            cpu_elapsed,
        ))
    }
    fn recognize_crop(&mut self, crop: RgbImage) -> Result<(String, f32)> {
        let input = Self::prepare_crop(crop, self.fixed_width);
        let tensor =
            TensorRef::from_array_view(([1usize, 3, 48, input.width], input.data.as_slice()))
                .map_err(|_| "invalid-prepared-input")?;
        let result = self.session.run(ort::inputs![tensor])?;
        let (shape, values) = result[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| "invalid-output-shape")?;
        if shape.len() != 3 || shape[0] != 1 {
            return Err("invalid-output-shape".into());
        }
        decode_ctc(values, shape[2] as usize, &self.dictionary)
    }
    pub fn prepare_frame(image: &RgbImage) -> Result<Vec<PreparedTitle>> {
        let (w, h) = image.dimensions();
        Ok(fuze_contract::titles::regions(w, h)?
            .into_iter()
            .map(|r| {
                let crop = image::imageops::crop_imm(image, r.x, r.y, r.width, r.height).to_image();
                Self::prepare_crop(trim_title_padding(crop), None)
            })
            .collect())
    }
    pub fn recognize(&mut self, image: &RgbImage) -> Result<FrameResult> {
        let (w, h) = image.dimensions();
        self.recognize_rois(w, h, |x, y, width, height| {
            Ok(image::imageops::crop_imm(image, x, y, width, height).to_image())
        })
    }
    pub fn recognize_bgra(
        &mut self,
        frame: &fuze_contract::frame::BgraFrame<'_>,
    ) -> Result<FrameResult> {
        self.recognize_rois(
            frame.width as u32,
            frame.height as u32,
            |x, y, width, height| {
                let bytes =
                    frame.rgb_roi(x as usize, y as usize, width as usize, height as usize)?;
                RgbImage::from_raw(width, height, bytes).ok_or_else(|| "invalid-roi-buffer".into())
            },
        )
    }
    pub fn recognize_atlas(
        &mut self,
        atlas: &fuze_contract::titles::Atlas<'_>,
    ) -> Result<FrameResult> {
        self.recognize_atlas_reusing(atlas, None)
    }
    pub fn recognize_atlas_reusing(
        &mut self,
        atlas: &fuze_contract::titles::Atlas<'_>,
        cached: Option<&reuse::ReusedSlots>,
    ) -> Result<FrameResult> {
        self.recognize_atlas_with_icons(atlas, cached, None, None)
    }
    /// Fast-path icon encoder (<2ms) with automatic zero-miss fallback to PaddleOCR
    /// for shared artwork groups, OOD/new-patch augments, stat shards, or skill choices.
    pub fn recognize_atlas_with_icons(
        &mut self,
        atlas: &fuze_contract::titles::Atlas<'_>,
        cached: Option<&reuse::ReusedSlots>,
        icons: Option<&[u8]>,
        icon_encoder: Option<&mut icon_encoder::IconEncoder>,
    ) -> Result<FrameResult> {
        self.recognize_crops_with_icons(atlas.layout, cached, icons, icon_encoder, |i| {
            RgbImage::from_raw(atlas.title_width, atlas.title_height, atlas.rgb_slot(i)?)
                .ok_or_else(|| "invalid-title-buffer".into())
        })
    }
    fn recognize_rois(
        &mut self,
        w: u32,
        h: u32,
        mut crop: impl FnMut(u32, u32, u32, u32) -> Result<RgbImage>,
    ) -> Result<FrameResult> {
        let regions = fuze_contract::titles::regions(w, h)?;
        self.recognize_crops_with_icons(fuze_contract::Layout::Three, None, None, None, |i| {
            let r = regions[i];
            crop(r.x, r.y, r.width, r.height)
        })
    }
    fn recognize_crops_with_icons(
        &mut self,
        layout: fuze_contract::Layout,
        cached: Option<&reuse::ReusedSlots>,
        icons: Option<&[u8]>,
        mut icon_encoder: Option<&mut icon_encoder::IconEncoder>,
        mut crop: impl FnMut(usize) -> Result<RgbImage>,
    ) -> Result<FrameResult> {
        let started = Instant::now();
        use fuze_contract::{CardSlots, Layout};
        let mut slots = CardSlots::from_fn(layout, |_| Slot::Unreadable);
        let mut shards = CardSlots::from_fn(layout, |_| false);
        let mut icon_fast_slots = CardSlots::from_fn(layout, |_| false);
        let mut title_reads =
            CardSlots::from_fn(layout, |_| fuze_contract::wire::TitleRead::Unknown);
        let mut inferred = false;
        let slot_icon_bytes = fuze_contract::wire::ICON_SLOT_BYTES;
        let valid_icons = icons.filter(|buf| buf.len() == layout.count() * slot_icon_bytes);
        // Tight OOD gate: monochrome Stat Anvil icons (e.g. shield silhouette) can reach ~0.78
        // cosine against augment icons; real augments score 0.94–0.99.
        let icon_cfg = icon_encoder::EncoderMatchConfig {
            min_cosine: 0.86,
            min_margin: 0.12,
        };
        // One recognition pass per card: try <2ms icon encoder first when available,
        // falling back cleanly to PaddleOCR on shared artwork, OOD, or removed IDs.
        for (i, slot) in slots.iter_mut().enumerate() {
            if let Some((previous, read)) = cached.and_then(|slots| slots.get(i)?.as_ref()) {
                *slot = previous.clone();
                title_reads[i] = *read;
                continue;
            }
            if let (Some(encoder), Some(icon_buf)) = (icon_encoder.as_deref_mut(), valid_icons) {
                let start = i * slot_icon_bytes;
                if let Some(rgb) = RgbImage::from_raw(
                    icon_encoder::INPUT_SIZE as u32,
                    icon_encoder::INPUT_SIZE as u32,
                    icon_buf[start..start + slot_icon_bytes].to_vec(),
                ) {
                    if let Ok(outcome) = encoder.match_rgb(&rgb, icon_cfg) {
                        if let Some((known, read)) = resolve_icon_outcome(&outcome, &self.id_names)
                        {
                            inferred = true;
                            *slot = known;
                            title_reads[i] = read;
                            icon_fast_slots[i] = true;
                            continue;
                        }
                    }
                }
            }
            inferred = true;
            let (name, confidence) = self.recognize_crop(trim_title_padding(crop(i)?))?;
            let shard_name = layout == Layout::Three && selection::shard_title(&name, 1.0);
            shards[i] = shard_name && confidence.is_finite() && confidence >= 0.9;
            if shard_name {
                title_reads[i] = fuze_contract::wire::TitleRead::StatShard;
            } else if let Some(choice) = (layout == Layout::Three)
                .then(|| fuze_contract::skill_choice::read(&name, confidence))
                .flatten()
            {
                *slot = choice;
                title_reads[i] = fuze_contract::wire::TitleRead::Exact;
            } else {
                (*slot, title_reads[i]) = self.catalog.read(&name, confidence);
            }
        }
        // If any slot in a 3-card screen read as a Stat Anvil shard or unrecognized non-catalog
        // title, re-verify any icon-only fast-path slots with PaddleOCR so an OOD shard/modal icon
        // can never poison the screen.
        if layout == Layout::Three
            && icon_fast_slots.iter().any(|&v| v)
            && title_reads.iter().any(|r| {
                matches!(
                    r,
                    fuze_contract::wire::TitleRead::StatShard
                        | fuze_contract::wire::TitleRead::NoCatalog
                )
            })
        {
            for i in 0..layout.count() {
                if !icon_fast_slots[i] {
                    continue;
                }
                let (name, confidence) = self.recognize_crop(trim_title_padding(crop(i)?))?;
                let shard_name = selection::shard_title(&name, 1.0);
                shards[i] = shard_name && confidence.is_finite() && confidence >= 0.9;
                if shard_name {
                    slots[i] = Slot::Unreadable;
                    title_reads[i] = fuze_contract::wire::TitleRead::StatShard;
                } else if let Some(choice) = fuze_contract::skill_choice::read(&name, confidence) {
                    slots[i] = choice;
                    title_reads[i] = fuze_contract::wire::TitleRead::Exact;
                } else {
                    let (ocr_slot, ocr_read) = self.catalog.read(&name, confidence);
                    // Only overwrite an icon fast-path match when OCR read a real title (matched
                    // or clean non-catalog) OR another slot already proved this is a StatShard
                    // screen; never discard a valid icon match due to hover-tooltip Empty/LowConf.
                    if shards.iter().any(|&v| v)
                        || !matches!(
                            ocr_read,
                            fuze_contract::wire::TitleRead::Empty
                                | fuze_contract::wire::TitleRead::LowConfidence
                        )
                    {
                        slots[i] = ocr_slot;
                        title_reads[i] = ocr_read;
                    }
                }
            }
        }
        Ok(FrameResult {
            title_kind: selection::classify(&slots, &shards),
            title_reads,
            slots,
            elapsed_ms: if inferred {
                started.elapsed().as_secs_f64() * 1000.0
            } else {
                0.0
            },
            selection_confirmed: false,
        })
    }
}

/// Gate an icon-encoder outcome against the live patch catalog so removed augments,
/// shared artwork groups, skill choices, and OOD inputs always defer to PaddleOCR.
pub(crate) fn resolve_icon_outcome(
    outcome: &icon_encoder::EncoderOutcome,
    id_names: &HashMap<u32, String>,
) -> Option<(Slot, fuze_contract::wire::TitleRead)> {
    let icon_encoder::EncoderOutcome::Unique {
        augment_id, cosine, ..
    } = outcome
    else {
        return None;
    };
    if !cosine.is_finite() || fuze_contract::skill_choice::get(*augment_id).is_some() {
        return None;
    }
    let name = id_names.get(augment_id)?;
    Some((
        Slot::Known {
            id: *augment_id,
            name: name.clone(),
            confidence: *cosine,
        },
        fuze_contract::wire::TitleRead::Exact,
    ))
}
// Fit oversized titles without stretching or clipping glyphs. Input geometry is not
// a GPU failure and must not consume the supervisor's one-shot CPU recovery.
fn pad_input(input: &PreparedTitle, fixed: Option<usize>) -> Result<Option<PreparedTitle>> {
    if !(16..=1024).contains(&input.width) || input.data.len() != 3 * 48 * input.width {
        return Err("invalid-prepared-input".into());
    }
    let Some(width) = fixed else { return Ok(None) };
    if input.width > width {
        let height = (48 * width / input.width).max(1);
        let top = (48 - height) / 2;
        let mut data = vec![0.; 3 * 48 * width];
        for channel in 0..3 {
            let plane = image::ImageBuffer::<image::Luma<f32>, _>::from_raw(
                input.width as u32,
                48,
                input.data[channel * 48 * input.width..(channel + 1) * 48 * input.width]
                    .iter()
                    .map(|v| (v + 1.0) * 0.5)
                    .collect::<Vec<_>>(),
            )
            .ok_or("invalid-prepared-input")?;
            let resized =
                image::imageops::resize(&plane, width as u32, height as u32, FilterType::Triangle);
            let start = channel * 48 * width + top * width;
            for (dst, value) in data[start..start + height * width]
                .iter_mut()
                .zip(resized.as_raw())
            {
                *dst = value * 2.0 - 1.0;
            }
        }
        return Ok(Some(PreparedTitle { width, data }));
    }
    if input.width == width {
        return Ok(None);
    }
    let mut data = vec![0.; 3 * 48 * width];
    for (src, dst) in input
        .data
        .chunks_exact(input.width)
        .zip(data.chunks_exact_mut(width))
    {
        dst[..src.len()].copy_from_slice(src);
    }
    Ok(Some(PreparedTitle { width, data }))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failure_categories_never_transport_error_text() {
        use fuze_contract::wire::InferenceFailure as F;
        for (text, expected) in [
            ("invalid-output-shape", F::OutputShape),
            ("invalid-output-value", F::OutputValue),
            ("invalid-prepared-input", F::Input),
            ("private path or OCR text", F::Unknown),
        ] {
            let error: Box<dyn std::error::Error> = text.into();
            assert_eq!(failure_category(error.as_ref()), expected);
        }
    }
    #[test]
    #[ignore = "explicit isolated ONNX/DirectML check; requires local runtime and model"]
    fn oversized_input_runs_on_real_directml_without_fallback() {
        let dll = std::env::var("FUZE_TEST_ORT").unwrap();
        ort::init_from(dll).commit().unwrap();
        let dictionary = serde_json::from_slice(
            &std::fs::read(std::env::var("FUZE_TEST_DICTIONARY").unwrap()).unwrap(),
        )
        .unwrap();
        let mut engine = Recognizer::with_backend(
            Path::new(&std::env::var("FUZE_TEST_MODEL").unwrap()),
            dictionary,
            HashMap::new(),
            Backend::DirectMl,
        )
        .unwrap();
        engine.warm_up().unwrap();
        for width in [512, 513, 768, 1024, 256, 1024, 512] {
            let input = PreparedTitle {
                width,
                data: vec![-1.0; 3 * 48 * width],
            };
            let result = engine.infer_prepared(&input).unwrap();
            assert_eq!(result.0, None);
            assert!(result.1.is_finite());
        }
    }
    #[test]
    fn thin_bright_band_fits_gpu_input_without_backend_failure() {
        let mut crop = RgbImage::new(310, 103);
        for y in 48..52 {
            for x in (35..275).step_by(4) {
                crop.put_pixel(x, y, image::Rgb([255, 255, 255]));
            }
        }
        let crop = trim_title_padding(crop);
        let input = Recognizer::prepare_crop(crop.clone(), None);
        assert!(input.width > 512);
        let fitted = pad_input(&input, Some(512)).unwrap().unwrap();
        assert_eq!(fitted.width, 512);
        assert_eq!(fitted.data.len(), 3 * 48 * 512);
        assert!(fitted.data.iter().all(|v| v.is_finite()));
        assert!(pad_input(&input, None).unwrap().is_none());
        let fitted = Recognizer::prepare_crop(crop, Some(512));
        assert_eq!(fitted.width, 512);
        assert_eq!(fitted.data.len(), 3 * 48 * 512);
        assert!(fitted.data[..512].iter().all(|&v| v == 0.));
        assert!(fitted.data[24 * 512..25 * 512].iter().any(|&v| v != 0.));
    }
    #[test]
    fn persistent_card_edge_does_not_hide_a_short_title_row() {
        let mut crop = RgbImage::from_pixel(165, 55, image::Rgb([0, 0, 0]));
        for y in 0..55 {
            for x in 13..=15 {
                crop.put_pixel(x, y, image::Rgb([230, 230, 210]));
            }
        }
        for y in 30..40 {
            for x in 58..89 {
                crop.put_pixel(x, y, image::Rgb([220, 220, 200]));
            }
        }
        let title = trim_title_padding(crop);
        assert!(title.height() < 25);
        assert!(title.width() < 100);
        assert!(title.pixels().any(|p| p[0] >= 200));
    }
    #[test]
    fn padding_preserves_channels_and_fits_overflow() {
        let input = PreparedTitle {
            width: 32,
            data: (0..3 * 48 * 32).map(|v| v as f32).collect(),
        };
        let padded = pad_input(&input, Some(512)).unwrap().unwrap();
        for row in 0..3 * 48 {
            assert_eq!(
                &padded.data[row * 512..row * 512 + 32],
                &input.data[row * 32..(row + 1) * 32]
            );
            assert!(padded.data[row * 512 + 32..(row + 1) * 512]
                .iter()
                .all(|v| *v == 0.));
        }
        let normalized = PreparedTitle {
            width: 32,
            data: (0..3).flat_map(|c| vec![c as f32 - 1.0; 48 * 32]).collect(),
        };
        let fitted = pad_input(&normalized, Some(16)).unwrap().unwrap();
        assert_eq!(fitted.data.len(), 3 * 48 * 16);
        for channel in 0..3 {
            let plane = &fitted.data[channel * 48 * 16..(channel + 1) * 48 * 16];
            assert!(plane[..12 * 16].iter().all(|v| *v == 0.));
            assert!(plane[36 * 16..].iter().all(|v| *v == 0.));
            assert!(plane[12 * 16..36 * 16]
                .iter()
                .all(|v| (*v - (channel as f32 - 1.0)).abs() < 0.00001));
        }
        assert!(pad_input(&input, None).unwrap().is_none());
    }
    #[test]
    fn ctc_blank_separates_repeated_characters_and_rejects_bad_shape() {
        let dictionary = vec!["".into(), "甲".into(), "乙".into()];
        let values = [0., 1., 0., 0., 1., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1.];
        assert_eq!(decode_ctc(&values, 3, &dictionary).unwrap().0, "甲甲乙");
        assert!(decode_ctc(&values, 4, &dictionary).is_err());
    }

    #[test]
    fn icon_fast_path_accepts_only_unique_live_catalog_augments() {
        use icon_encoder::EncoderOutcome;
        let id_names =
            HashMap::from([(1004u32, "回归基本功".into()), (1152u32, "钢化你心".into())]);
        let hit = resolve_icon_outcome(
            &EncoderOutcome::Unique {
                augment_id: 1004,
                cosine: 0.96,
                margin: 0.35,
            },
            &id_names,
        )
        .unwrap();
        assert_eq!(
            hit,
            (
                Slot::Known {
                    id: 1004,
                    name: "回归基本功".into(),
                    confidence: 0.96,
                },
                fuze_contract::wire::TitleRead::Exact,
            )
        );
        // Removed / unknown-in-catalog augment falls back to PaddleOCR.
        assert!(resolve_icon_outcome(
            &EncoderOutcome::Unique {
                augment_id: 99999,
                cosine: 0.99,
                margin: 0.4,
            },
            &id_names,
        )
        .is_none());
        // Shared artwork group and Unknown/OOD always fall back to PaddleOCR.
        assert!(resolve_icon_outcome(
            &EncoderOutcome::SharedGroup {
                candidate_ids: vec![1004, 1152],
                cosine: 0.98,
                margin: 0.4,
            },
            &id_names,
        )
        .is_none());
        assert!(resolve_icon_outcome(&EncoderOutcome::Unknown, &id_names).is_none());
    }
}
