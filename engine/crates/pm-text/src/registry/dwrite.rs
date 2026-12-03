//! The DirectWrite font registry: the Windows counterpart of `coretext.rs`,
//! with the same API, following Chromium's Windows font matching
//! (`FontCache` over Skia's DirectWrite font manager) where `coretext.rs`
//! follows its macOS one.
//!
//! * Families match with `IDWriteFontFamily::GetFirstMatchingFont`, then by
//!   PostScript or full name; system-ui is Segoe UI, ui-monospace Consolas,
//!   the standard and last-resort font Times New Roman (Chrome's Windows
//!   defaults), the emoji font Segoe UI Emoji.
//! * Character fallback is `IDWriteFontFallback::MapCharacters` from the
//!   primary face's family, weight, style and stretch.
//! * Faces read the font file DirectWrite resolved (mapped when it lives in
//!   the Windows font folder, which only administrators write), at the index
//!   DirectWrite reports; named instances of variable fonts carry their axis
//!   values as coordinates.
//! * The collection is the system's plus the files this process registered
//!   ([`crate::system_fonts::register_for_process`]), rebuilt after every
//!   change of the installed fonts.
//! * `sbix` advances and CoreText's synthesized hyphen glyphs are Apple-only:
//!   none here.

use super::{
    FaceSource, FallbackManifest, FamilyInfo, MANIFEST_SAMPLES, ManifestFace, ProjectDescriptors,
    ProjectStyle, ScriptFallback, StyleInfo, content_key, select_face, source_key, web_synthesis,
};
use crate::font::{FaceFacts, FaceId, FaceInfo, FontBytes, FontDesc, FontResolver, WebDescriptors};
use crate::sfnt::build_sfnt;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{HSTRING, Interface, PCWSTR, implement};

const NORMAL_WEIGHT: i32 = 400;
const BOLD_WEIGHT: i32 = 600;
const LOCALE: &str = "en-us";
/// The families Chrome's Windows build uses where `coretext.rs` names macOS
/// ones.
const SYSTEM_UI: &str = "Segoe UI";
const MONOSPACE: &str = "Consolas";
const STANDARD: &str = "Times New Roman";
const EMOJI: &str = "Segoe UI Emoji";
const LAST_RESORT_SECOND: &str = "Segoe UI";

/// A typeface the registry has handed out, with what character fallback
/// asks DirectWrite from it.
struct Face {
    info: FaceInfo,
    family: String,
    weight: i32,
    italic: bool,
    stretch: DWRITE_FONT_STRETCH,
}

/// A project font face, as in `coretext.rs`.
struct ProjectFace {
    family: String,
    descriptors: ProjectDescriptors,
    data: FontBytes,
    blob: String,
    postscript_name: String,
    style_name: String,
}

/// Errors from registering fonts with the registry.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("the data is not a font DirectWrite and the web font sanitizer accept")]
    NotAFont,
    #[error("unknown face {0}")]
    UnknownFace(u32),
    #[error("unknown font blob {0}")]
    UnknownBlob(String),
    #[error("font blob {blob} has no face {index}: {source}")]
    Subset {
        blob: String,
        index: u32,
        source: read_fonts::ReadError,
    },
}

/// Byte lengths of font payloads retained by this registry (as in
/// `coretext.rs`).
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FontMemoryUsage {
    pub files: usize,
    pub file_bytes: u64,
    pub table_fonts: usize,
    pub table_font_bytes: u64,
    pub blobs: usize,
    pub blob_bytes: u64,
    pub sources: usize,
    pub source_bytes: u64,
    pub project_faces: usize,
    pub project_face_bytes: u64,
    pub faces: usize,
    pub face_bytes: u64,
    pub subsets: usize,
    pub subset_bytes: u64,
    pub unique_full_bytes: u64,
    pub total_unique_payload_bytes: u64,
}

fn unique_font_bytes<'a>(fonts: impl IntoIterator<Item = &'a FontBytes>) -> u64 {
    let mut seen = HashSet::new();
    fonts
        .into_iter()
        .filter(|data| seen.insert(data.id()))
        .map(|data| data.as_slice().len() as u64)
        .sum()
}

/// The DirectWrite objects every lookup uses.
struct Dw {
    collection: IDWriteFontCollection1,
    fallback: IDWriteFontFallback,
}

impl Dw {
    /// The shared factory, the system collection with this process's
    /// registered files added, and the system fallback.
    fn new() -> Option<Dw> {
        // SAFETY: DirectWrite calls on owned interfaces with valid arguments.
        unsafe {
            let factory: IDWriteFactory3 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            let mut system = None;
            factory.GetSystemFontCollection(false, &mut system, false).ok()?;
            let system: IDWriteFontCollection1 = system?.cast().ok()?;
            let private = crate::system_fonts::private_files();
            let collection = if private.is_empty() {
                system
            } else {
                let builder = factory.CreateFontSetBuilder().ok()?;
                builder.AddFontSet(&system.GetFontSet().ok()?).ok()?;
                let builder1: Option<IDWriteFontSetBuilder1> = builder.cast().ok();
                for path in &private {
                    if let (Some(b), Ok(file)) = (
                        &builder1,
                        factory.CreateFontFileReference(&HSTRING::from(path.as_os_str()), None),
                    ) {
                        let _ = b.AddFontFile(&file);
                    }
                }
                let set = builder.CreateFontSet().ok()?;
                factory.CreateFontCollectionFromFontSet(&set).ok()?
            };
            let fallback = factory.GetSystemFontFallback().ok()?;
            Some(Dw {
                collection,
                fallback,
            })
        }
    }
}

/// A localized string list's en-US entry, else its first.
fn localized(strings: &IDWriteLocalizedStrings) -> String {
    // SAFETY: buffers are sized as DirectWrite reports.
    unsafe {
        let (mut index, mut exists) = (0u32, windows::core::BOOL(0));
        let _ = strings.FindLocaleName(&HSTRING::from(LOCALE), &mut index, &mut exists);
        if !exists.as_bool() {
            index = 0;
        }
        let Ok(len) = strings.GetStringLength(index) else {
            return String::new();
        };
        let mut buf = vec![0u16; len as usize + 1];
        if strings.GetString(index, &mut buf).is_err() {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

/// The font's informational string `id` (PostScript name, full name).
fn informational(font: &IDWriteFont, id: DWRITE_INFORMATIONAL_STRING_ID) -> Option<String> {
    // SAFETY: owned interfaces and valid out pointers.
    unsafe {
        let (mut strings, mut exists) = (None, windows::core::BOOL(0));
        font.GetInformationalStrings(id, &mut strings, &mut exists).ok()?;
        let strings = strings.filter(|_| exists.as_bool())?;
        Some(localized(&strings)).filter(|s| !s.is_empty())
    }
}

fn family_name(font: &IDWriteFont) -> String {
    // SAFETY: owned interfaces.
    unsafe {
        font.GetFontFamily()
            .and_then(|f| f.GetFamilyNames())
            .map(|n| localized(&n))
            .unwrap_or_default()
    }
}

fn postscript_name(font: &IDWriteFont) -> String {
    informational(font, DWRITE_INFORMATIONAL_STRING_POSTSCRIPT_NAME).unwrap_or_default()
}

fn weight_of(font: &IDWriteFont) -> i32 {
    // SAFETY: a plain getter.
    unsafe { font.GetWeight().0 }
}

fn italic_of(font: &IDWriteFont) -> bool {
    // SAFETY: a plain getter.
    unsafe { font.GetStyle() != DWRITE_FONT_STYLE_NORMAL }
}

/// The local file and face index behind `face`, when it has one.
fn face_file(face: &IDWriteFontFace) -> Option<(PathBuf, u32)> {
    // SAFETY: buffers sized as DirectWrite reports; owned interfaces.
    unsafe {
        let mut count = 0;
        face.GetFiles(&mut count, None).ok()?;
        let mut files = vec![None; count as usize];
        face.GetFiles(&mut count, Some(files.as_mut_ptr())).ok()?;
        let file = files.into_iter().next()??;
        let mut key = std::ptr::null_mut();
        let mut key_size = 0;
        file.GetReferenceKey(&mut key, &mut key_size).ok()?;
        let loader: IDWriteLocalFontFileLoader = file.GetLoader().ok()?.cast().ok()?;
        let len = loader.GetFilePathLengthFromKey(key, key_size).ok()?;
        let mut path = vec![0u16; len as usize + 1];
        loader.GetFilePathFromKey(key, key_size, &mut path).ok()?;
        let path = PathBuf::from(String::from_utf16_lossy(&path[..len as usize]));
        Some((path, face.GetIndex()))
    }
}

/// A big-endian OpenType tag from DirectWrite's little-endian axis tag.
fn axis_tag(tag: DWRITE_FONT_AXIS_TAG) -> u32 {
    tag.0.swap_bytes()
}

/// The axis values of a named instance of a variable font.
fn coordinates(face: &IDWriteFontFace) -> Vec<(u32, f32)> {
    // SAFETY: owned interfaces; the buffer holds the reported count.
    unsafe {
        let Ok(face5) = face.cast::<IDWriteFontFace5>() else {
            return vec![];
        };
        if !face5.HasVariations().as_bool() {
            return vec![];
        }
        let n = face5.GetFontAxisValueCount();
        let mut values = vec![DWRITE_FONT_AXIS_VALUE::default(); n as usize];
        if face5.GetFontAxisValues(&mut values).is_err() {
            return vec![];
        }
        let mut coords: Vec<(u32, f32)> = values.iter().map(|v| (axis_tag(v.axisTag), v.value)).collect();
        coords.sort_by_key(|c| c.0);
        coords
    }
}

/// The tables DirectWrite can serve for a face with no local file.
const TABLES: &[&[u8; 4]] = &[
    b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cmap", b"glyf", b"loca",
    b"CFF ", b"CFF2", b"GSUB", b"GPOS", b"GDEF", b"BASE", b"kern", b"fvar", b"gvar", b"avar",
    b"HVAR", b"MVAR", b"STAT", b"cvar", b"COLR", b"CPAL", b"SVG ", b"CBDT", b"CBLC", b"sbix",
    b"vhea", b"vmtx", b"VORG", b"VVAR", b"MATH", b"meta", b"prep", b"fpgm", b"cvt ", b"gasp",
    b"hdmx", b"VDMX", b"LTSH", b"EBDT", b"EBLC", b"EBSC", b"JSTF",
];

/// An sfnt rebuilt from the tables DirectWrite serves.
fn sfnt_from_tables(face: &IDWriteFontFace) -> Vec<u8> {
    let mut tables: Vec<(u32, Vec<u8>)> = Vec::new();
    for tag in TABLES {
        // DirectWrite's table tags are little-endian.
        let dw_tag = u32::from_le_bytes(**tag);
        // SAFETY: the table pointer is valid until released below.
        unsafe {
            let (mut data, mut size, mut context, mut exists) =
                (std::ptr::null_mut(), 0u32, std::ptr::null_mut(), windows::core::BOOL(0));
            if face
                .TryGetFontTable(dw_tag, &mut data, &mut size, &mut context, &mut exists)
                .is_ok()
                && exists.as_bool()
            {
                let bytes = std::slice::from_raw_parts(data as *const u8, size as usize).to_vec();
                face.ReleaseFontTable(context);
                tables.push((u32::from_be_bytes(**tag), bytes));
            }
        }
    }
    build_sfnt(&mut tables)
}

/// The name-table string `id` of face `index` of `data` (English first).
fn name_string(data: &[u8], index: u32, id: u16) -> Option<String> {
    use read_fonts::{FontRef, TableProvider};
    let font = FontRef::from_index(data, index).ok()?;
    let name = font.name().ok()?;
    let mut found = None;
    for rec in name.name_record() {
        if rec.name_id().to_u16() != id {
            continue;
        }
        let Ok(s) = rec.string(name.string_data()) else {
            continue;
        };
        let english = rec.language_id() == 0x409 || rec.platform_id() == 1;
        if english || found.is_none() {
            found = Some(s.to_string());
        }
        if english {
            break;
        }
    }
    found
}

/// The text DirectWrite's fallback analyzes: one string, one locale.
#[implement(IDWriteTextAnalysisSource)]
struct Source {
    text: Vec<u16>,
    locale: Vec<u16>,
}

impl IDWriteTextAnalysisSource_Impl for Source_Impl {
    fn GetTextAtPosition(
        &self,
        position: u32,
        text: *mut *mut u16,
        length: *mut u32,
    ) -> windows::core::Result<()> {
        // SAFETY: DirectWrite passes valid out pointers; the text lives as
        // long as this object.
        unsafe {
            if (position as usize) < self.text.len() {
                *text = self.text.as_ptr().add(position as usize) as *mut u16;
                *length = self.text.len() as u32 - position;
            } else {
                *text = std::ptr::null_mut();
                *length = 0;
            }
        }
        Ok(())
    }

    fn GetTextBeforePosition(
        &self,
        position: u32,
        text: *mut *mut u16,
        length: *mut u32,
    ) -> windows::core::Result<()> {
        // SAFETY: as above.
        unsafe {
            if position > 0 && (position as usize) <= self.text.len() {
                *text = self.text.as_ptr() as *mut u16;
                *length = position;
            } else {
                *text = std::ptr::null_mut();
                *length = 0;
            }
        }
        Ok(())
    }

    fn GetParagraphReadingDirection(&self) -> DWRITE_READING_DIRECTION {
        DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
    }

    fn GetLocaleName(
        &self,
        _position: u32,
        length: *mut u32,
        locale: *mut *mut u16,
    ) -> windows::core::Result<()> {
        // SAFETY: as above; the locale is NUL-terminated.
        unsafe {
            *length = self.text.len() as u32;
            *locale = self.locale.as_ptr() as *mut u16;
        }
        Ok(())
    }

    fn GetNumberSubstitution(
        &self,
        _position: u32,
        length: *mut u32,
        substitution: windows::core::OutRef<'_, IDWriteNumberSubstitution>,
    ) -> windows::core::Result<()> {
        // SAFETY: as above.
        unsafe { *length = self.text.len() as u32 };
        substitution.write(None)
    }
}

pub struct CoreTextRegistry {
    dw: Dw,
    faces: Vec<Face>,
    by_key: HashMap<String, FaceId>,
    unavailable: HashSet<String>,
    family_cache: HashMap<(String, u32, bool, u32), Option<FaceId>>,
    /// Installed font files read so far, with their blob keys.
    files: HashMap<PathBuf, (FontBytes, String)>,
    /// Fonts DirectWrite serves only as tables, by PostScript name.
    table_fonts: HashMap<String, (FontBytes, String)>,
    /// Every blob a face reads, by key.
    blobs: HashMap<String, FontBytes>,
    variable: HashMap<String, Option<FaceId>>,
    project: Vec<ProjectFace>,
    /// `PM.fontSource(family)` sources, by family.
    sources: HashMap<String, (FontBytes, String)>,
    subsets: HashMap<(String, u32), Arc<Vec<u8>>>,
    manifests: HashMap<String, FallbackManifest>,
    generation: u64,
    /// The installed-font epoch its lookups were made under.
    system_epoch: u64,
}

impl CoreTextRegistry {
    /// The registry. DirectWrite has no main-thread requirement.
    pub fn new() -> Self {
        Self::try_new().expect("DirectWrite is unavailable")
    }

    /// `new`, or `None` when DirectWrite cannot be created.
    pub fn try_new() -> Option<Self> {
        Some(CoreTextRegistry {
            dw: Dw::new()?,
            faces: Vec::new(),
            by_key: HashMap::new(),
            unavailable: HashSet::new(),
            family_cache: HashMap::new(),
            files: HashMap::new(),
            table_fonts: HashMap::new(),
            blobs: HashMap::new(),
            variable: HashMap::new(),
            project: Vec::new(),
            sources: HashMap::new(),
            subsets: HashMap::new(),
            manifests: HashMap::new(),
            generation: 0,
            system_epoch: {
                crate::system_fonts::watch();
                crate::system_fonts::epoch()
            },
        })
    }

    /// Installed font files read so far, with their sizes.
    pub fn files_read(&self) -> Vec<(PathBuf, u64)> {
        let mut out: Vec<(PathBuf, u64)> = self
            .files
            .iter()
            .map(|(p, (d, _))| (p.clone(), d.as_slice().len() as u64))
            .collect();
        out.sort();
        out
    }

    /// Only counts and byte lengths, as in `coretext.rs`.
    pub fn memory_usage(&self) -> FontMemoryUsage {
        let mut usage = FontMemoryUsage {
            files: self.files.len(),
            table_fonts: self.table_fonts.len(),
            blobs: self.blobs.len(),
            sources: self.sources.len(),
            project_faces: self.project.len(),
            faces: self.faces.len(),
            subsets: self.subsets.len(),
            ..FontMemoryUsage::default()
        };
        let bytes = |data: &FontBytes| data.as_slice().len() as u64;
        usage.file_bytes = self.files.values().map(|(data, _)| bytes(data)).sum();
        usage.table_font_bytes = self.table_fonts.values().map(|(data, _)| bytes(data)).sum();
        usage.blob_bytes = self.blobs.values().map(bytes).sum();
        usage.source_bytes = self.sources.values().map(|(data, _)| bytes(data)).sum();
        usage.project_face_bytes = self.project.iter().map(|face| bytes(&face.data)).sum();
        usage.face_bytes = self.faces.iter().map(|face| bytes(&face.info.data)).sum();
        usage.subset_bytes = self.subsets.values().map(|bytes| bytes.len() as u64).sum();
        usage.unique_full_bytes = unique_font_bytes(
            self.files
                .values()
                .map(|(data, _)| data)
                .chain(self.table_fonts.values().map(|(data, _)| data))
                .chain(self.blobs.values())
                .chain(self.sources.values().map(|(data, _)| data))
                .chain(self.project.iter().map(|face| &face.data))
                .chain(self.faces.iter().map(|face| &face.info.data)),
        );
        usage.total_unique_payload_bytes = usage.unique_full_bytes + usage.subset_bytes;
        usage
    }

    pub fn faces(&self) -> impl Iterator<Item = (FaceId, &FaceInfo)> {
        self.faces
            .iter()
            .enumerate()
            .map(|(i, f)| (i as FaceId, &f.info))
    }

    /// As in `coretext.rs`: project font changes plus installed font changes.
    pub fn generation(&self) -> u64 {
        self.generation.wrapping_add(crate::system_fonts::epoch())
    }

    /// After a change of the installed fonts, retires everything resolved
    /// before it and rebuilds the collection.
    fn sync_system(&mut self) {
        let epoch = crate::system_fonts::epoch();
        if epoch == self.system_epoch {
            return;
        }
        self.system_epoch = epoch;
        if let Some(dw) = Dw::new() {
            self.dw = dw;
        }
        self.by_key.clear();
        self.unavailable.clear();
        self.family_cache.clear();
        self.files.clear();
        self.table_fonts.clear();
        self.variable.clear();
        self.manifests.clear();
    }

    // ------------------------------------------------------------ project fonts

    /// Registers a project font face under `family`, as in `coretext.rs`.
    pub fn add_project_font(
        &mut self,
        family: &str,
        data: &[u8],
        index: u32,
        descriptors: ProjectDescriptors,
    ) -> Result<(), RegistryError> {
        let (data, blob) = sanitized_web_font(data, index)?;
        self.sources
            .insert(family.to_string(), (data.clone(), blob.clone()));
        self.blobs.insert(blob.clone(), data.clone());
        let postscript_name = name_string(data.as_slice(), 0, 6).unwrap_or_default();
        let style_name = name_string(data.as_slice(), 0, 17)
            .or_else(|| name_string(data.as_slice(), 0, 2))
            .unwrap_or_default();
        self.project.push(ProjectFace {
            family: family.to_string(),
            descriptors,
            data,
            blob,
            postscript_name,
            style_name,
        });
        self.changed();
        Ok(())
    }

    /// Sets the variable-font source for `family` without registering a family.
    pub fn set_font_source(&mut self, family: &str, data: &[u8]) -> Result<(), RegistryError> {
        let (data, blob) = sanitized_web_font(data, 0)?;
        self.blobs.insert(blob.clone(), data.clone());
        self.sources.insert(family.to_string(), (data, blob));
        self.changed();
        Ok(())
    }

    /// CoreText's cascade warm-up has no DirectWrite counterpart: the system
    /// fallback is ready once the factory exists.
    pub fn warm_fallback(&self, _face: FaceId) {}

    /// Removes every project font and source (a project closed).
    pub fn clear_project_fonts(&mut self) {
        self.project.clear();
        self.sources.clear();
        self.changed();
    }

    fn changed(&mut self) {
        self.variable.clear();
        self.generation += 1;
    }

    /// `FontFaceCache::Get`: the project face for `family` at `desc`.
    fn project_face(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        let candidates: Vec<usize> = (0..self.project.len())
            .filter(|&i| self.project[i].family.eq_ignore_ascii_case(family))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let descriptors: Vec<ProjectDescriptors> = candidates
            .iter()
            .rev()
            .map(|&i| self.project[i].descriptors)
            .collect();
        let chosen = candidates[candidates.len() - 1 - select_face(&descriptors, desc)?];
        let (bold, italic) = web_synthesis(&self.project[chosen].descriptors, desc);
        let p = &self.project[chosen];
        let handle = Handle {
            family: p.family.clone(),
            postscript_name: p.postscript_name.clone(),
            weight: p.descriptors.weight.0 as i32,
            italic: p.descriptors.style != ProjectStyle::Normal,
            stretch: DWRITE_FONT_STRETCH_NORMAL,
            face: None,
        };
        let custom = Custom {
            data: p.data.clone(),
            index: 0,
            blob: p.blob.clone(),
            web: Some(p.descriptors.web()),
        };
        Some(self.intern(handle, bold, italic, Some(custom)))
    }

    // ------------------------------------------------------------ enumeration

    /// Installed families, then project families not already listed.
    pub fn family_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        // SAFETY: owned interfaces; indices below the reported count.
        unsafe {
            for i in 0..self.dw.collection.GetFontFamilyCount() {
                if let Ok(names) = self.dw.collection.GetFontFamily(i).and_then(|f| f.GetFamilyNames()) {
                    out.push(localized(&names));
                }
            }
        }
        out.sort_by_key(|s| s.to_lowercase());
        let mut seen: HashSet<String> = out.iter().map(|s| s.to_lowercase()).collect();
        for p in &self.project {
            if seen.insert(p.family.to_lowercase()) {
                out.push(p.family.clone());
            }
        }
        out
    }

    /// The installed family's fonts (no simulations).
    fn family_fonts(&self, family: &str) -> Vec<IDWriteFont> {
        // SAFETY: owned interfaces; indices below the reported counts.
        unsafe {
            let (mut index, mut exists) = (0u32, windows::core::BOOL(0));
            if self
                .dw
                .collection
                .FindFamilyName(&HSTRING::from(family), &mut index, &mut exists)
                .is_err()
                || !exists.as_bool()
            {
                return vec![];
            }
            let Ok(f) = self.dw.collection.GetFontFamily(index) else {
                return vec![];
            };
            (0..f.GetFontCount())
                .filter_map(|i| f.GetFont(i).ok().and_then(|font| font.cast::<IDWriteFont>().ok()))
                .filter(|font| font.GetSimulations() == DWRITE_FONT_SIMULATIONS_NONE)
                .collect()
        }
    }

    /// One family's faces and whether any of them is variable.
    pub fn family_info(&mut self, family: &str) -> Option<FamilyInfo> {
        self.sync_system();
        let project: Vec<StyleInfo> = self
            .project
            .iter()
            .filter(|p| p.family.eq_ignore_ascii_case(family))
            .map(|p| StyleInfo {
                name: p.style_name.clone(),
                postscript_name: p.postscript_name.clone(),
                weight: p.descriptors.weight.0,
                italic: p.descriptors.style != ProjectStyle::Normal,
            })
            .collect();
        if !project.is_empty() {
            let variable = self
                .project
                .iter()
                .filter(|p| p.family.eq_ignore_ascii_case(family))
                .any(|p| !crate::font::axes(p.data.as_slice(), 0).is_empty());
            return Some(FamilyInfo {
                name: family.to_string(),
                styles: project,
                variable,
                project: true,
            });
        }
        let fonts = self.family_fonts(family);
        if fonts.is_empty() {
            return None;
        }
        let mut styles = Vec::new();
        let mut variable = false;
        for font in &fonts {
            // SAFETY: owned interfaces.
            let name = unsafe { font.GetFaceNames().map(|n| localized(&n)).unwrap_or_default() };
            styles.push(StyleInfo {
                name,
                postscript_name: postscript_name(font),
                weight: weight_of(font) as f32,
                italic: italic_of(font),
            });
            if !variable {
                // SAFETY: owned interfaces.
                variable = unsafe { font.CreateFontFace() }
                    .ok()
                    .and_then(|f| f.cast::<IDWriteFontFace5>().ok())
                    .is_some_and(|f| unsafe { f.HasVariations() }.as_bool());
            }
        }
        styles.sort_by(|a, b| a.weight.total_cmp(&b.weight).then(a.italic.cmp(&b.italic)));
        Some(FamilyInfo {
            name: family.to_string(),
            styles,
            variable,
            project: false,
        })
    }

    /// The faces of `family` as font sources, for level 2 layout.
    pub fn family_faces(&mut self, family: &str) -> Vec<FaceSource> {
        self.sync_system();
        let project: Vec<FaceSource> = self
            .project
            .iter()
            .filter(|p| p.family.eq_ignore_ascii_case(family))
            .map(|p| FaceSource {
                blob: p.blob.clone(),
                index: 0,
                postscript_name: p.postscript_name.clone(),
            })
            .collect();
        if !project.is_empty() {
            return project;
        }
        let mut fonts = self.family_fonts(family);
        if fonts.is_empty() {
            for italic in [false, true] {
                let desc = FontDesc {
                    weight: 400.0,
                    italic,
                    size: 16.0,
                };
                fonts.extend(self.match_font_family(family, &desc));
            }
        }
        let mut out: Vec<FaceSource> = Vec::new();
        for font in fonts {
            // SAFETY: owned interfaces.
            let Ok(face) = (unsafe { font.CreateFontFace() }) else {
                continue;
            };
            let (_, index, blob) = self.font_bytes(&face, &postscript_name(&font));
            let source = FaceSource {
                blob,
                index,
                postscript_name: postscript_name(&font),
            };
            if !out
                .iter()
                .any(|f| f.blob == source.blob && f.index == source.index)
            {
                out.push(source);
            }
        }
        out
    }

    /// The fallback order level 2 layout gives Parley, built from
    /// DirectWrite's fallback for `MANIFEST_SAMPLES` from `base_family`.
    pub fn fallback_manifest(&mut self, base_family: &str) -> FallbackManifest {
        self.sync_system();
        if let Some(m) = self.manifests.get(base_family) {
            return m.clone();
        }
        let manifest = self.build_fallback_manifest(base_family);
        self.manifests
            .insert(base_family.to_string(), manifest.clone());
        manifest
    }

    fn build_fallback_manifest(&mut self, base_family: &str) -> FallbackManifest {
        let mut manifest = FallbackManifest {
            base_family: base_family.to_string(),
            ..Default::default()
        };
        let mut bases = Vec::new();
        for weight in [400.0, 700.0] {
            let desc = FontDesc {
                weight,
                italic: false,
                size: 16.0,
            };
            bases.extend(self.match_font_family(base_family, &desc));
        }
        let Some(first) = bases.first().cloned() else {
            return manifest;
        };
        let base_name = family_name(&first);
        let mut faces: Vec<ManifestFace> = Vec::new();
        let mut add_face = |reg: &mut Self, family: &str, font: &IDWriteFont| {
            // SAFETY: owned interfaces.
            let Ok(face) = (unsafe { font.CreateFontFace() }) else {
                return;
            };
            let ps = postscript_name(font);
            let (_, index, blob) = reg.font_bytes(&face, &ps);
            let face = ManifestFace {
                family: family.to_string(),
                source: FaceSource {
                    blob,
                    index,
                    postscript_name: ps,
                },
            };
            if !faces.contains(&face) {
                faces.push(face);
            }
        };
        for base in &bases {
            add_face(self, base_family, base);
        }
        for (script, language, sample) in MANIFEST_SAMPLES {
            let mut entry: Option<ScriptFallback> = None;
            for base in &bases {
                let Some(font) = self.map_characters(
                    sample,
                    language.unwrap_or(LOCALE),
                    &family_name(base),
                    weight_of(base),
                    italic_of(base),
                    // SAFETY: a plain getter.
                    unsafe { base.GetStretch() },
                ) else {
                    continue;
                };
                let mut family = family_name(&font);
                if family.is_empty() {
                    continue;
                }
                if family == base_name {
                    family = base_family.to_string();
                } else {
                    add_face(self, &family, &font);
                }
                let e = entry.get_or_insert_with(|| ScriptFallback {
                    script: script.to_string(),
                    language: language.map(str::to_string),
                    families: Vec::new(),
                });
                if !e.families.contains(&family) {
                    e.families.push(family);
                }
            }
            if let Some(e) = entry.filter(|e| !manifest.scripts.contains(e)) {
                manifest.scripts.push(e);
            }
        }
        for weight in [400.0, 700.0] {
            let desc = FontDesc {
                weight,
                italic: false,
                size: 16.0,
            };
            if let Some(f) = self.match_font_family(EMOJI, &desc) {
                let family = family_name(&f);
                add_face(self, &family, &f);
                manifest.emoji = Some(family);
            }
        }
        manifest.last_resort = self
            .match_font_family(
                STANDARD,
                &FontDesc {
                    weight: 400.0,
                    italic: false,
                    size: 16.0,
                },
            )
            .map(|f| family_name(&f));
        manifest.faces = faces;
        manifest
    }

    // ------------------------------------------------------------ answers

    /// Answers a batch of resolver queries, as in `coretext.rs`.
    pub fn answer(
        &mut self,
        queries: &[crate::answers::Query],
    ) -> Result<crate::answers::Answers, RegistryError> {
        use crate::answers::Query;
        self.sync_system();
        for q in queries {
            if let Query::Fallback { primary: id, .. }
            | Query::EmAdvance { face: id, .. }
            | Query::SbixMetric { face: id, .. } = q
                && *id as usize >= self.faces.len()
            {
                return Err(RegistryError::UnknownFace(*id));
            }
        }
        Ok(crate::answers::answer_batch(self, queries))
    }

    // ------------------------------------------------------------ bytes and subsets

    /// The bytes of a blob a face reads.
    pub fn blob(&self, key: &str) -> Option<FontBytes> {
        self.blobs.get(key).cloned()
    }

    /// The metrics-and-shaping subset of face `index` of blob `key` (cached).
    pub fn subset(&mut self, key: &str, index: u32) -> Result<Arc<Vec<u8>>, RegistryError> {
        if let Some(s) = self.subsets.get(&(key.to_string(), index)) {
            return Ok(s.clone());
        }
        let data = self
            .blobs
            .get(key)
            .ok_or_else(|| RegistryError::UnknownBlob(key.to_string()))?;
        let (bytes, _) =
            crate::subset::metrics_subset(data.as_slice(), index).map_err(|source| {
                RegistryError::Subset {
                    blob: key.to_string(),
                    index,
                    source,
                }
            })?;
        let bytes = Arc::new(bytes);
        self.subsets.insert((key.to_string(), index), bytes.clone());
        Ok(bytes)
    }

    /// Face `index` of blob `key` whole, as a single-face font.
    pub fn whole(&self, key: &str, index: u32) -> Result<Vec<u8>, RegistryError> {
        let data = self
            .blobs
            .get(key)
            .ok_or_else(|| RegistryError::UnknownBlob(key.to_string()))?;
        crate::subset::whole_face(data.as_slice(), index).map_err(|source| RegistryError::Subset {
            blob: key.to_string(),
            index,
            source,
        })
    }

    // ------------------------------------------------------------ faces

    fn file_bytes(&mut self, path: &Path) -> Option<(FontBytes, String)> {
        if let Some(f) = self.files.get(path) {
            return Some(f.clone());
        }
        let meta = std::fs::metadata(path).ok()?;
        let version = crate::file_version::FileVersion::read(&meta);
        let changed = (version.changed.0 as u128) * 1_000_000_000 + version.changed.1 as u128;
        let key = source_key(
            &path.to_string_lossy(),
            version.len,
            (changed << 64) | u128::from(version.modified),
        );
        // Fonts in the Windows font folder change only through an
        // administrator's install: mapped. Others are read.
        let data = if mappable_font_file(path) {
            let file = std::fs::File::open(path).ok()?;
            // SAFETY: only administrators write the Windows font folder, and
            // an install replaces files rather than rewriting them.
            let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
            FontBytes::from_shared(Arc::new(MappedFont(map)))
        } else {
            FontBytes::new(std::fs::read(path).ok()?)
        };
        self.blobs.insert(key.clone(), data.clone());
        self.files
            .insert(path.to_path_buf(), (data.clone(), key.clone()));
        crate::system_fonts::note_read(path, version);
        Some((data, key))
    }

    fn font_bytes(&mut self, face: &IDWriteFontFace, ps: &str) -> (FontBytes, u32, String) {
        if let Some((path, index)) = face_file(face)
            && let Some((data, key)) = self.file_bytes(&path)
        {
            return (data, index, key);
        }
        if let Some((d, key)) = self.table_fonts.get(ps) {
            return (d.clone(), 0, key.clone());
        }
        let bytes = sfnt_from_tables(face);
        let key = content_key(&bytes);
        let d = FontBytes::new(bytes);
        self.blobs.insert(key.clone(), d.clone());
        self.table_fonts.insert(ps.to_string(), (d.clone(), key.clone()));
        (d, 0, key)
    }

    fn intern(
        &mut self,
        handle: Handle,
        synthetic_bold: bool,
        synthetic_italic: bool,
        custom: Option<Custom>,
    ) -> FaceId {
        let ps = handle.postscript_name.clone();
        let coords = handle.face.as_ref().map(coordinates).unwrap_or_default();
        let custom_key = custom
            .as_ref()
            .map(|c| format!("custom:{}:{}:{:?}", c.blob, c.index, c.web))
            .unwrap_or_default();
        let typeface_key = format!("{ps}|{coords:?}{custom_key}");
        let key = format!("{typeface_key}|{synthetic_bold}|{synthetic_italic}");
        if let Some(&id) = self.by_key.get(&key) {
            return id;
        }
        let is_custom = custom.is_some();
        let (data, index, blob, web) = match (custom, &handle.face) {
            (Some(c), _) => (c.data, c.index, c.blob, c.web),
            (None, Some(face)) => {
                let (d, i, b) = self.font_bytes(face, &ps);
                (d, i, b, None)
            }
            (None, None) => (FontBytes::new(Vec::new()), 0, String::new(), None),
        };
        let facts = FaceFacts::of(data.as_slice(), index);
        let info = FaceInfo {
            data,
            index,
            blob,
            coords,
            synthetic_bold,
            synthetic_italic,
            custom: is_custom,
            web,
            synthesized_hyphens: [None, None],
            fallback_key: (!ps.is_empty()).then(|| ps.clone()),
            postscript_name: ps,
            typeface_key,
            facts,
        };
        let id = self.faces.len() as FaceId;
        self.faces.push(Face {
            info,
            family: handle.family,
            weight: handle.weight,
            italic: handle.italic,
            stretch: handle.stretch,
        });
        self.by_key.insert(key, id);
        id
    }

    /// `FontCache::CreateFontPlatformData` for a family name.
    fn create_platform_data(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        if family.starts_with('.') {
            return None;
        }
        let font = self.match_font_family(family, desc)?;
        let weight = weight_of(&font);
        let italic = italic_of(&font);
        let synthetic_bold = desc.weight > 500.0 && weight < BOLD_WEIGHT;
        let synthetic_italic = desc.italic && !italic;
        let handle = Handle::of(&font)?;
        Some(self.intern(handle, synthetic_bold, synthetic_italic, None))
    }

    /// `FontPlatformDataCache::GetOrCreateFontPlatformData` with alternates.
    fn get_font_data(
        &mut self,
        family: &str,
        desc: &FontDesc,
        allow_alternate: bool,
    ) -> Option<FaceId> {
        let key = (
            family.to_string(),
            desc.weight.to_bits(),
            desc.italic,
            desc.size.to_bits(),
        );
        if let Some(r) = self.family_cache.get(&key)
            && (r.is_some() || !allow_alternate)
        {
            return *r;
        }
        let mut result = self.create_platform_data(family, desc);
        self.family_cache.insert(key.clone(), result);
        if result.is_none()
            && allow_alternate
            && let Some(alt) = alternate_family(family)
        {
            result = self.get_font_data(alt, desc, false);
            if result.is_some() {
                self.family_cache.insert(key, result);
            }
        }
        result
    }

    /// The installed variable-font source `inspectFont(family)` finds, as in
    /// `coretext.rs`.
    fn installed_variable_source(&mut self, family: &str) -> Option<(FontBytes, String)> {
        for path in installed_family_files(&self.dw, family) {
            let Some((data, _)) = self.file_bytes(&path) else {
                continue;
            };
            let Ok(file) = read_fonts::FileRef::new(data.as_slice()) else {
                continue;
            };
            let variable = file
                .fonts()
                .enumerate()
                .any(|(i, _)| !crate::font::axes(data.as_slice(), i as u32).is_empty());
            if !variable {
                continue;
            }
            if let Ok(source) = sanitized_web_font(data.as_slice(), 0) {
                return Some(source);
            }
        }
        None
    }

    // ------------------------------------------------------------ matching

    fn match_font_family(&mut self, family: &str, desc: &FontDesc) -> Option<IDWriteFont> {
        let family = if family == "system-ui" {
            SYSTEM_UI
        } else if family.eq_ignore_ascii_case("ui-monospace") {
            // An installed family of that name takes precedence over the alias.
            if self.family_fonts(family).is_empty() { MONOSPACE } else { family }
        } else if self.family_fonts(family).is_empty() {
            // A family the system doesn't have: Apple system families get a
            // Windows stand-in; anything else falls through to PostScript
            // and full-name matching (a PostScript name is not a family, so
            // `family_fonts` is empty for those too).
            self.apple_family_alias(family).unwrap_or(family)
        } else {
            family
        };
        self.match_installed_family(family, desc)
    }

    /// The Windows family that stands in for an Apple system family the
    /// system doesn't have, or `None` when `family` isn't one of them. The
    /// first installed candidate wins.
    fn apple_family_alias(&self, family: &str) -> Option<&'static str> {
        const ALIASES: &[(&[&str], &[&str])] = &[
            (
                &["sf pro", "sf pro text", "sf ui"],
                &["Segoe UI Variable Text", SYSTEM_UI],
            ),
            (
                &["sf pro display", "sf pro rounded"],
                &["Segoe UI Variable Display", SYSTEM_UI],
            ),
            (&["sf mono", "menlo"], &["Cascadia Mono", MONOSPACE]),
            (&["new york"], &["Georgia", "Cambria"]),
            (&["helvetica neue"], &["Arial"]),
        ];
        let lower = family.to_lowercase();
        for (apples, candidates) in ALIASES {
            if apples.contains(&lower.as_str()) {
                return Some(
                    candidates
                        .iter()
                        .copied()
                        .find(|c| !self.family_fonts(c).is_empty())
                        .unwrap_or(candidates[0]),
                );
            }
        }
        None
    }

    /// `MatchFontFamily` on Windows: DirectWrite's family matching, then the
    /// PostScript and full names.
    fn match_installed_family(&mut self, family: &str, desc: &FontDesc) -> Option<IDWriteFont> {
        if family.is_empty() || self.unavailable.contains(family) {
            return None;
        }
        let weight = DWRITE_FONT_WEIGHT((desc.weight as i32).clamp(1, 999));
        let style = if desc.italic {
            DWRITE_FONT_STYLE_ITALIC
        } else {
            DWRITE_FONT_STYLE_NORMAL
        };
        // SAFETY: owned interfaces and valid out pointers.
        let found = unsafe {
            let (mut index, mut exists) = (0u32, windows::core::BOOL(0));
            let by_family = self
                .dw
                .collection
                .FindFamilyName(&HSTRING::from(family), &mut index, &mut exists)
                .is_ok()
                && exists.as_bool();
            if by_family {
                self.dw
                    .collection
                    .GetFontFamily(index)
                    .and_then(|f| f.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, style))
                    .ok()
            } else {
                self.match_by_name(family)
            }
        };
        if found.is_none() {
            self.unavailable.insert(family.to_string());
        }
        found
    }

    /// The installed font whose PostScript or full name is `name`.
    fn match_by_name(&self, name: &str) -> Option<IDWriteFont> {
        // SAFETY: owned interfaces; property strings outlive the calls.
        unsafe {
            let set = self.dw.collection.GetFontSet().ok()?;
            let value = HSTRING::from(name);
            for id in [DWRITE_FONT_PROPERTY_ID_POSTSCRIPT_NAME, DWRITE_FONT_PROPERTY_ID_FULL_NAME] {
                let property = DWRITE_FONT_PROPERTY {
                    propertyId: id,
                    propertyValue: PCWSTR(value.as_ptr()),
                    localeName: PCWSTR::null(),
                };
                let Ok(matching) = set.GetMatchingFonts2(&[property]) else {
                    continue;
                };
                if matching.GetFontCount() == 0 {
                    continue;
                }
                let face = matching.GetFontFaceReference(0).ok()?.CreateFontFace().ok()?;
                return self.dw.collection.GetFontFromFontFace(&face).ok();
            }
            None
        }
    }

    /// `IDWriteFontFallback::MapCharacters` for `text` from a base family.
    fn map_characters(
        &self,
        text: &str,
        locale: &str,
        family: &str,
        weight: i32,
        italic: bool,
        stretch: DWRITE_FONT_STRETCH,
    ) -> Option<IDWriteFont> {
        let text: Vec<u16> = text.encode_utf16().collect();
        let len = text.len() as u32;
        let mut locale: Vec<u16> = locale.encode_utf16().collect();
        locale.push(0);
        let source: IDWriteTextAnalysisSource = Source { text, locale }.into();
        let base = HSTRING::from(family);
        // SAFETY: owned interfaces; out pointers valid for the call.
        unsafe {
            let (mut mapped, mut font, mut scale) = (0u32, None, 0f32);
            self.dw
                .fallback
                .MapCharacters(
                    &source,
                    0,
                    len,
                    &self.dw.collection,
                    &base,
                    DWRITE_FONT_WEIGHT(weight.clamp(1, 999)),
                    if italic {
                        DWRITE_FONT_STYLE_ITALIC
                    } else {
                        DWRITE_FONT_STYLE_NORMAL
                    },
                    stretch,
                    &mut mapped,
                    &mut font,
                    &mut scale,
                )
                .ok()?;
            font.filter(|_| mapped > 0)
        }
    }

    /// `GetSubstituteFont` on Windows.
    fn alternate_for_char(&mut self, desc: &FontDesc, ch: u32, primary: FaceId) -> Option<FaceId> {
        let text = char::from_u32(ch)?.to_string();
        let base = &self.faces[primary as usize];
        let bold = base.weight >= BOLD_WEIGHT || base.info.synthetic_bold || desc.weight >= BOLD_WEIGHT as f32;
        let italic = base.italic || base.info.synthetic_italic || desc.italic;
        let font = self.map_characters(
            &text,
            LOCALE,
            &base.family.clone(),
            desc.weight as i32,
            italic,
            base.stretch,
        )?;
        let synthetic_bold = bold && weight_of(&font) < BOLD_WEIGHT;
        let synthetic_italic = italic && !italic_of(&font);
        let handle = Handle::of(&font)?;
        Some(self.intern(handle, synthetic_bold, synthetic_italic, None))
    }
}

/// What the registry keeps of a resolved font: its family and style (for
/// fallback asks) and its face (for bytes and coordinates).
struct Handle {
    family: String,
    postscript_name: String,
    weight: i32,
    italic: bool,
    stretch: DWRITE_FONT_STRETCH,
    face: Option<IDWriteFontFace>,
}

impl Handle {
    fn of(font: &IDWriteFont) -> Option<Handle> {
        // SAFETY: owned interfaces.
        unsafe {
            Some(Handle {
                family: family_name(font),
                postscript_name: postscript_name(font),
                weight: weight_of(font),
                italic: italic_of(font),
                stretch: font.GetStretch(),
                face: Some(font.CreateFontFace().ok()?),
            })
        }
    }
}

/// A face registered from bytes (a project font or a variable `FontFace`).
struct Custom {
    data: FontBytes,
    index: u32,
    blob: String,
    web: Option<WebDescriptors>,
}

/// Whether a font file is mapped rather than read: in the Windows font
/// folder, which only administrators write.
fn mappable_font_file(path: &Path) -> bool {
    let windir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    path.starts_with(windir.join("Fonts"))
}

/// A read-only mapping of a system font file.
struct MappedFont(memmap2::Mmap);

impl AsRef<[u8]> for MappedFont {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Sanitizes web font data as Blink does (OTS table selection).
fn sanitized_web_font(data: &[u8], index: u32) -> Result<(FontBytes, String), RegistryError> {
    let clean = crate::sanitize::sanitize(data, index).ok_or(RegistryError::NotAFont)?;
    let blob = content_key(&clean);
    Ok((FontBytes::new(clean), blob))
}

impl Default for CoreTextRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FontResolver for CoreTextRegistry {
    fn face(&self, id: FaceId) -> &FaceInfo {
        &self.faces[id as usize].info
    }

    fn family(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        self.sync_system();
        if let Some(f) = self.project_face(family, desc) {
            return Some(f);
        }
        self.get_font_data(family, desc, true)
    }

    fn standard(&mut self, desc: &FontDesc) -> Option<FaceId> {
        self.sync_system();
        // Chrome's Windows default standard font.
        self.get_font_data(STANDARD, desc, true)
    }

    fn fallback_for_char(
        &mut self,
        desc: &FontDesc,
        ch: u32,
        primary: FaceId,
        emoji_presentation: bool,
    ) -> Option<FaceId> {
        if emoji_presentation {
            match self.get_font_data(EMOJI, desc, true) {
                Some(f) => Some(f),
                None => self.alternate_for_char(desc, ch, primary),
            }
        } else {
            self.alternate_for_char(desc, ch, primary)
        }
    }

    fn last_resort(&mut self, desc: &FontDesc) -> Option<FaceId> {
        self.sync_system();
        self.get_font_data(STANDARD, desc, true)
            .or_else(|| self.get_font_data(LAST_RESORT_SECOND, desc, true))
    }

    fn variable_face(&mut self, family: &str) -> Option<FaceId> {
        self.sync_system();
        if let Some(v) = self.variable.get(family) {
            return *v;
        }
        let source = match self.sources.get(family) {
            Some((data, blob)) => Some((data.clone(), blob.clone())),
            None => self.installed_variable_source(family),
        };
        let face = source.map(|(data, blob)| {
            self.blobs.insert(blob.clone(), data.clone());
            let handle = Handle {
                family: family.to_string(),
                postscript_name: name_string(data.as_slice(), 0, 6).unwrap_or_default(),
                weight: NORMAL_WEIGHT,
                italic: false,
                stretch: DWRITE_FONT_STRETCH_NORMAL,
                face: None,
            };
            self.intern(
                handle,
                false,
                false,
                Some(Custom {
                    data,
                    index: 0,
                    blob,
                    web: None,
                }),
            )
        });
        self.variable.insert(family.to_string(), face);
        face
    }

    /// CoreText's strike-sized color advances are Apple's; DirectWrite has
    /// no `sbix` strikes to size.
    fn em_advance(&mut self, _face: FaceId, _size: f32) -> Option<f32> {
        None
    }

    fn sbix_metric_rect(&mut self, _face: FaceId, _glyph: u32, _size: f32) -> Option<[f64; 4]> {
        None
    }
}

/// `alternate_family` of `coretext.rs`.
fn alternate_family(family: &str) -> Option<&'static str> {
    match family.to_ascii_lowercase().as_str() {
        "courier" => Some("Courier New"),
        "courier new" => Some("Courier"),
        "times" => Some("Times New Roman"),
        "times new roman" => Some("Times"),
        "arial" => Some("Helvetica"),
        "helvetica" => Some("Arial"),
        _ => None,
    }
}

/// Files of the installed faces whose family, full or PostScript name is
/// `family`, Regular faces first, then by PostScript name.
fn installed_family_files(dw: &Dw, family: &str) -> Vec<PathBuf> {
    let normalize = |s: &str| {
        s.trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_lowercase()
    };
    let key = normalize(family);
    if key.is_empty() {
        return vec![];
    }
    let mut candidates: Vec<(String, bool, PathBuf)> = Vec::new();
    // SAFETY: owned interfaces; indices below the reported counts.
    unsafe {
        for i in 0..dw.collection.GetFontFamilyCount() {
            let Ok(f) = dw.collection.GetFontFamily(i) else {
                continue;
            };
            let fam = f.GetFamilyNames().map(|n| localized(&n)).unwrap_or_default();
            for j in 0..f.GetFontCount() {
                let Ok(font) = f.GetFont(j) else { continue };
                if font.GetSimulations() != DWRITE_FONT_SIMULATIONS_NONE {
                    continue;
                }
                let ps = postscript_name(&font);
                let full = informational(&font, DWRITE_INFORMATIONAL_STRING_FULL_NAME);
                if ![Some(fam.clone()), full.clone(), Some(ps.clone())]
                    .iter()
                    .flatten()
                    .any(|n| normalize(n) == key)
                {
                    continue;
                }
                let style = font.GetFaceNames().map(|n| localized(&n)).unwrap_or_default();
                let Some((path, _)) = font.CreateFontFace().ok().and_then(|face| face_file(&face)) else {
                    continue;
                };
                candidates.push((ps, style.to_lowercase().contains("regular"), path));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.sort_by_key(|c| !c.1);
    candidates.dedup_by(|a, b| a.2 == b.2);
    candidates.into_iter().map(|(_, _, path)| path).collect()
}

/// Every installed family's name, for the font pickers (the role
/// `NSFontManager.availableFontFamilies` fills on macOS). Unique, sorted.
pub fn installed_families() -> Vec<String> {
    let Some(dw) = Dw::new() else {
        return Vec::new();
    };
    // SAFETY: owned collection; indices below the reported count.
    let count = unsafe { dw.collection.GetFontFamilyCount() };
    let mut seen = std::collections::HashSet::new();
    let mut families = Vec::new();
    for i in 0..count {
        let name = unsafe {
            dw.collection
                .GetFontFamily(i)
                .and_then(|f| f.GetFamilyNames())
                .map(|n| localized(&n))
                .unwrap_or_default()
        };
        if !name.is_empty() && seen.insert(name.to_lowercase()) {
            families.push(name);
        }
    }
    families.sort_unstable();
    families
}

/// What an installed family offers for variation (`inspectFont`), as in
/// `coretext.rs`.
pub fn installed_family_axes(family: &str) -> Option<Vec<crate::font::Axis>> {
    let dw = Dw::new()?;
    let files = installed_family_files(&dw, family);
    if files.is_empty() {
        return None;
    }
    for path in files {
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        let Ok(file) = read_fonts::FileRef::new(data.as_slice()) else {
            continue;
        };
        for i in 0..file.fonts().count() {
            let axes = crate::font::axes(data.as_slice(), i as u32);
            if !axes.is_empty() {
                return Some(axes);
            }
        }
    }
    Some(vec![])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(weight: f32, italic: bool) -> FontDesc {
        FontDesc {
            weight,
            italic,
            size: 16.0,
        }
    }

    #[test]
    fn lists_and_matches_installed_families() {
        let mut r = CoreTextRegistry::new();
        let names = r.family_names();
        assert!(names.iter().any(|n| n == "Arial"), "{names:?}");
        assert!(names.iter().any(|n| n == "Segoe UI"), "{names:?}");
        let info = r.family_info("Segoe UI").expect("Segoe UI");
        assert!(info.styles.iter().any(|s| s.weight == 400.0 && !s.italic));
        assert!(info.styles.iter().any(|s| s.weight == 700.0 && !s.italic));
        let regular = r.family("Arial", &desc(400.0, false)).unwrap();
        let bold = r.family("Arial", &desc(700.0, false)).unwrap();
        assert_ne!(regular, bold);
        assert!(!r.face(bold).synthetic_bold);
        assert!(r.family("No Such Family 7f3a", &desc(400.0, false)).is_none());
    }

    #[test]
    fn face_bytes_are_the_file_on_disk() {
        let mut r = CoreTextRegistry::new();
        let id = r.family("Arial", &desc(400.0, false)).unwrap();
        let face = r.face(id).clone();
        let path = r.files_read().into_iter().next().expect("a file was read").0;
        assert_eq!(face.data.as_slice(), std::fs::read(path).unwrap().as_slice());
        assert_eq!(face.postscript_name, "ArialMT");
    }

    #[test]
    fn characters_fall_back_to_installed_fonts() {
        let mut r = CoreTextRegistry::new();
        let arial = r.family("Arial", &desc(400.0, false)).unwrap();
        let cjk = r.fallback_for_char(&desc(400.0, false), 0x4E2D, arial, false).unwrap();
        assert_ne!(cjk, arial);
        let emoji = r.fallback_for_char(&desc(400.0, false), 0x1F600, arial, true).unwrap();
        assert!(r.face(emoji).postscript_name.contains("Emoji"), "{}", r.face(emoji).postscript_name);
    }

    #[test]
    fn apple_system_families_substitute_installed_windows_ones() {
        let mut r = CoreTextRegistry::new();
        for (apple, windows) in [
            ("SF Pro Display", "Segoe"),
            ("SF Pro", "Segoe"),
            ("Helvetica Neue", "Arial"),
            ("New York", "Georg"),
            ("SF Mono", ""),
            ("Menlo", ""),
        ] {
            if !r.family_fonts(apple).is_empty() {
                continue; // the real family is installed: no substitution
            }
            let id = r
                .family(apple, &desc(400.0, false))
                .unwrap_or_else(|| panic!("{apple} substitutes"));
            let fam = r.face(id).postscript_name.clone();
            if !windows.is_empty() {
                assert!(fam.contains(windows), "{apple} -> {fam}");
            }
        }
        // A family that isn't an Apple alias and isn't installed stays missing.
        assert!(r.family("No Such Family 7f3a", &desc(400.0, false)).is_none());
    }
}
