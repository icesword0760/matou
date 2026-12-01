use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

pub const SYSTEM_SOUND_ID: &str = "system";
pub const MAX_CUSTOM_SOUND_BYTES: u64 = 5 * 1024 * 1024;
const CONFIG_FILE: &str = "notification-sound-config.json";
const SOUNDS_DIR: &str = "notification-sounds";

pub struct BuiltinSound {
    pub id: &'static str,
    pub zh_name: &'static str,
    pub en_name: &'static str,
    pub zh_desc: &'static str,
    pub en_desc: &'static str,
}

pub const BUILTIN_SOUNDS: &[BuiltinSound] = &[
    BuiltinSound {
        id: SYSTEM_SOUND_ID,
        zh_name: "系统默认",
        en_name: "System default",
        zh_desc: "跟随系统通知提示音",
        en_desc: "Follows your system notification sound",
    },
    BuiltinSound {
        id: "marimba",
        zh_name: "清脆木琴",
        en_name: "Crisp marimba",
        zh_desc: "轻快两连音",
        en_desc: "Two bright, light notes",
    },
    BuiltinSound {
        id: "chime",
        zh_name: "温和风铃",
        en_name: "Soft chime",
        zh_desc: "柔和清亮泛音",
        en_desc: "Soft, shimmering overtones",
    },
    BuiltinSound {
        id: "double",
        zh_name: "双音提醒",
        en_name: "Double chime",
        zh_desc: "清晰干脆",
        en_desc: "A clear, crisp pair of tones",
    },
    BuiltinSound {
        id: "chord",
        zh_name: "柔和和弦",
        en_name: "Gentle chord",
        zh_desc: "温暖收尾",
        en_desc: "A warm, gentle finish",
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomSound {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub size_bytes: u64,
}

impl CustomSound {
    fn from_config(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?;
        let name = value["name"].as_str()?;
        let file_name = value["fileName"].as_str()?;
        let size_bytes = value["sizeBytes"].as_u64()?;
        let suffix = id.strip_prefix("custom-")?;
        let extension = audio_extension(Path::new(file_name))?;
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || file_name != format!("{id}.{extension}")
            || name.is_empty()
            || size_bytes == 0
            || size_bytes > MAX_CUSTOM_SOUND_BYTES
        {
            return None;
        }
        Some(Self {
            id: id.into(),
            name: name.into(),
            file_name: file_name.into(),
            size_bytes,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundSnapshot {
    pub selected: String,
    pub custom_sounds: Vec<CustomSound>,
}

impl Default for SoundSnapshot {
    fn default() -> Self {
        Self {
            selected: SYSTEM_SOUND_ID.into(),
            custom_sounds: Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImportSoundError {
    UnsupportedFormat,
    FileTooLarge,
    Unreadable,
    InvalidAudio,
    StorageFailed(String),
}

impl From<io::Error> for ImportSoundError {
    fn from(error: io::Error) -> Self {
        Self::StorageFailed(error.to_string())
    }
}

pub struct NotificationSoundLibrary {
    root: Option<PathBuf>,
    state: SoundSnapshot,
}

impl NotificationSoundLibrary {
    pub fn load(data_root: Option<PathBuf>) -> Self {
        let mut library = Self {
            root: data_root,
            state: SoundSnapshot::default(),
        };
        let Some(root) = &library.root else {
            return library;
        };
        let Some(config) = fs::read(root.join(CONFIG_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            return library;
        };
        let directory = root.join(SOUNDS_DIR);
        if let Some(sounds) = config["customSounds"].as_array() {
            for sound in sounds.iter().filter_map(CustomSound::from_config) {
                // Accept only the library's own regular copies, never a symlink.
                if fs::symlink_metadata(directory.join(&sound.file_name))
                    .is_ok_and(|metadata| metadata.is_file())
                    && !library
                        .state
                        .custom_sounds
                        .iter()
                        .any(|known| known.id == sound.id)
                {
                    library.state.custom_sounds.push(sound);
                }
            }
        }
        if let Some(selected) = config["selected"].as_str()
            && library.contains(selected)
        {
            library.state.selected = selected.into();
        }
        library
    }

    pub fn snapshot(&self) -> SoundSnapshot {
        self.state.clone()
    }

    pub fn selected_id(&self) -> &str {
        &self.state.selected
    }

    pub fn uses_system_default(&self) -> bool {
        self.selected_id() == SYSTEM_SOUND_ID
    }

    fn contains(&self, id: &str) -> bool {
        BUILTIN_SOUNDS.iter().any(|sound| sound.id == id)
            || self.state.custom_sounds.iter().any(|sound| sound.id == id)
    }

    fn save(&self, state: &SoundSnapshot) -> io::Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let sounds: Vec<_> = state
            .custom_sounds
            .iter()
            .map(|sound| {
                json!({
                    "id": sound.id,
                    "name": sound.name,
                    "fileName": sound.file_name,
                    "sizeBytes": sound.size_bytes,
                })
            })
            .collect();
        let encoded = serde_json::to_vec_pretty(&json!({
            "selected": state.selected,
            "customSounds": sounds,
        }))?;
        let staged = root.join(format!(".notification-sound-config-{}.tmp", sound_nonce()));
        write_and_publish(&staged, &root.join(CONFIG_FILE), &encoded)
    }

    pub fn select(&mut self, id: &str) -> bool {
        if !self.contains(id) {
            return false;
        }
        if self.selected_id() == id {
            return true;
        }
        let mut next = self.snapshot();
        next.selected = id.into();
        if let Err(error) = self.save(&next) {
            eprintln!("Save notification sound selection: {error}");
            return false;
        }
        self.state = next;
        true
    }

    pub fn import_from_path(&mut self, source: &Path) -> Result<CustomSound, ImportSoundError> {
        let extension = audio_extension(source).ok_or(ImportSoundError::UnsupportedFormat)?;
        let name = source
            .file_name()
            .ok_or(ImportSoundError::Unreadable)?
            .to_string_lossy()
            .into_owned();
        let metadata = fs::metadata(source).map_err(|_| ImportSoundError::Unreadable)?;
        if !metadata.is_file() {
            return Err(ImportSoundError::Unreadable);
        }
        if metadata.len() > MAX_CUSTOM_SOUND_BYTES {
            return Err(ImportSoundError::FileTooLarge);
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        File::open(source)
            .map_err(|_| ImportSoundError::Unreadable)?
            .take(MAX_CUSTOM_SOUND_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ImportSoundError::Unreadable)?;
        let size_bytes = bytes.len() as u64;
        if size_bytes > MAX_CUSTOM_SOUND_BYTES {
            return Err(ImportSoundError::FileTooLarge);
        }
        if size_bytes == 0 {
            return Err(ImportSoundError::InvalidAudio);
        }

        let root = self.root.as_ref().ok_or_else(|| {
            ImportSoundError::StorageFailed("Notification data directory is unavailable".into())
        })?;
        let id = format!("custom-{}", sound_nonce());
        let file_name = format!("{id}.{extension}");
        let staged = root.join(format!(".{id}.tmp.{extension}"));
        let directory = root.join(SOUNDS_DIR);
        let target = directory.join(&file_name);
        let sound = CustomSound {
            id,
            name,
            file_name,
            size_bytes,
        };

        // Validate the exact bytes we are publishing. The original file can
        // change or disappear after the picker returns.
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        let result = (|| {
            output.write_all(&bytes)?;
            output.sync_all()?;
            drop(output);
            if !platform::can_load(&staged) {
                return Err(ImportSoundError::InvalidAudio);
            }
            fs::create_dir_all(&directory)?;
            fs::rename(&staged, &target)?;
            let mut next = self.snapshot();
            next.selected = sound.id.clone();
            next.custom_sounds.push(sound.clone());
            if let Err(error) = self.save(&next) {
                let _ = fs::remove_file(&target);
                return Err(error.into());
            }
            self.state = next;
            Ok(sound)
        })();
        if result.is_err() {
            let _ = fs::remove_file(staged);
        }
        result
    }

    pub fn remove_custom(&mut self, id: &str) -> bool {
        let Some(root) = &self.root else { return false };
        let Some(index) = self
            .state
            .custom_sounds
            .iter()
            .position(|sound| sound.id == id)
        else {
            return false;
        };
        let mut next = self.snapshot();
        let sound = next.custom_sounds.remove(index);
        let path = root.join(SOUNDS_DIR).join(sound.file_name);
        platform::release_file(&path);
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("Delete notification sound: {error}");
            return false;
        }
        if next.selected == id {
            next.selected = SYSTEM_SOUND_ID.into();
        }
        if let Err(error) = self.save(&next) {
            // Loading prunes the removed copy even if the old config survives.
            eprintln!("Save deleted notification sound: {error}");
        }
        self.state = next;
        true
    }

    pub fn play_selected(&self) {
        self.preview(self.selected_id());
    }

    pub fn preview(&self, id: &str) {
        let custom_file = || {
            let sound = self
                .state
                .custom_sounds
                .iter()
                .find(|sound| sound.id == id)?;
            Some(SoundSource::File(
                self.root.as_ref()?.join(SOUNDS_DIR).join(&sound.file_name),
            ))
        };
        let source = builtin_wav(id).map(SoundSource::Wav).or_else(custom_file);
        platform::replace(source);
    }

    pub fn play_system_default() {
        platform::replace(None);
    }
}

fn audio_extension(path: &Path) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "mp3" | "wav" | "m4a" => Some(extension),
        "aiff" | "aif" | "caf" if cfg!(target_os = "macos") => Some(extension),
        _ => None,
    }
}

fn sound_nonce() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{millis:x}-{:x}-{sequence:x}", std::process::id())
}

fn write_and_publish(staged: &Path, destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(staged, destination));
    if result.is_err() {
        let _ = fs::remove_file(staged);
    }
    result
}

enum SoundSource {
    Wav(&'static [u8]),
    File(PathBuf),
}

fn play_or_default(
    source: Option<SoundSource>,
    play: impl FnOnce(SoundSource) -> bool,
    default_sound: impl FnOnce(),
) {
    if !source.is_some_and(play) {
        default_sound();
    }
}

fn builtin_wav(id: &str) -> Option<&'static [u8]> {
    static MARIMBA: OnceLock<Vec<u8>> = OnceLock::new();
    static CHIME: OnceLock<Vec<u8>> = OnceLock::new();
    static DOUBLE: OnceLock<Vec<u8>> = OnceLock::new();
    static CHORD: OnceLock<Vec<u8>> = OnceLock::new();
    let (cache, duration, notes): (_, _, &[Note]) = match id {
        "marimba" => (
            &MARIMBA,
            0.48,
            &[
                Note(0.00, 0.25, 659.25, 0.17, 3.0, 0.16),
                Note(0.12, 0.36, 987.77, 0.16, 3.0, 0.13),
            ],
        ),
        "chime" => (
            &CHIME,
            0.68,
            &[
                Note(0.00, 0.68, 783.99, 0.14, 2.76, 0.23),
                Note(0.07, 0.61, 1174.66, 0.06, 2.5, 0.18),
            ],
        ),
        "double" => (
            &DOUBLE,
            0.39,
            &[
                Note(0.00, 0.16, 880.0, 0.16, 2.0, 0.07),
                Note(0.18, 0.21, 880.0, 0.15, 2.0, 0.07),
            ],
        ),
        "chord" => (
            &CHORD,
            0.62,
            &[
                Note(0.00, 0.57, 440.0, 0.080, 2.0, 0.12),
                Note(0.02, 0.58, 554.37, 0.065, 2.0, 0.10),
                Note(0.04, 0.58, 659.25, 0.065, 2.0, 0.09),
            ],
        ),
        _ => return None,
    };
    Some(cache.get_or_init(|| synthesize_wav(duration, notes)))
}

// Onset, duration, frequency, amplitude, overtone ratio, overtone amplitude.
struct Note(f32, f32, f32, f32, f32, f32);

fn synthesize_wav(duration: f32, notes: &[Note]) -> Vec<u8> {
    const RATE: u32 = 44_100;
    let frames = (duration * RATE as f32).ceil() as u32 + 1;
    let data_len = frames * 2;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block alignment
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());

    let smooth = |value: f32| {
        let x = value.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    for frame in 0..frames {
        let time = frame as f32 / RATE as f32;
        let mut sample = 0.0;
        for &Note(onset, length, frequency, volume, overtone, mix) in notes {
            let elapsed = time - onset;
            if !(0.0..length).contains(&elapsed) {
                continue;
            }
            let phase = std::f32::consts::TAU * frequency * elapsed;
            let envelope = smooth(elapsed / 0.014)
                * smooth((length - elapsed) / 0.075)
                * (-3.5 * elapsed / length).exp();
            sample += volume * envelope * (phase.sin() + mix * (phase * overtone).sin());
        }
        let pcm = (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        wav.extend_from_slice(&pcm.to_le_bytes());
    }
    wav
}

#[cfg(target_os = "macos")]
mod platform {
    use std::{cell::RefCell, ffi::c_void, path::Path, ptr};

    use cocoa::{
        appkit::NSSound,
        base::{NO, YES, id, nil},
        foundation::NSData,
    };
    use core_foundation::{base::TCFType, string::CFString};
    use objc::{
        Message,
        rc::{StrongPtr, autoreleasepool},
        runtime::{Class, Sel},
    };

    use super::{SoundSource, play_or_default};

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        fn NSBeep();
    }

    #[repr(C)]
    struct DispatchQueue {
        _opaque: [u8; 0],
    }

    unsafe extern "C" {
        fn pthread_main_np() -> i32;
        static _dispatch_main_q: DispatchQueue;
        fn dispatch_async_f(
            queue: *const DispatchQueue,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }

    thread_local! {
        // All playback and release operations for this instance run on AppKit's main thread.
        static ACTIVE_SOUND: RefCell<Option<StrongPtr>> = const { RefCell::new(None) };
    }

    fn load_sound(initialize: impl FnOnce(id) -> id) -> Option<StrongPtr> {
        let class = Class::get("NSSound")?;
        let allocated: id = unsafe { class.send_message(Sel::register("alloc"), ()) }.ok()?;
        if allocated.is_null() {
            return None;
        }
        let sound = initialize(allocated);
        // The initializer owns the allocation on failure; a successful initializer returns +1.
        (!sound.is_null()).then(|| unsafe { StrongPtr::new(sound) })
    }

    fn open_file(path: &Path) -> Option<StrongPtr> {
        let path = CFString::new(path.to_str()?);
        load_sound(|sound| unsafe {
            // The binding in cocoa 0.26 spells the second selector component differently.
            (&*sound)
                .send_message(
                    Sel::register("initWithContentsOfFile:byReference:"),
                    (path.as_concrete_TypeRef() as id, NO),
                )
                .unwrap_or(nil)
        })
    }

    fn open_wav(wav: &[u8]) -> Option<StrongPtr> {
        load_sound(|sound| unsafe {
            let data = NSData::dataWithBytes_length_(nil, wav.as_ptr().cast(), wav.len() as _);
            NSSound::initWithData_(sound, data)
        })
    }

    pub(super) fn can_load(path: &Path) -> bool {
        autoreleasepool(|| {
            open_file(path).is_some_and(|sound| {
                let duration = unsafe { (*sound).duration() };
                duration.is_finite() && duration > 0.0
            })
        })
    }

    pub(super) fn release_file(_: &Path) {
        // NSSound owns the loaded data and does not lock the library copy.
    }

    pub(super) fn replace(source: Option<SoundSource>) {
        if unsafe { pthread_main_np() } != 0 {
            replace_on_main(source);
        } else {
            extern "C" fn replace_callback(context: *mut c_void) {
                let source = unsafe { Box::from_raw(context.cast::<Option<SoundSource>>()) };
                replace_on_main(*source);
            }
            let context = Box::into_raw(Box::new(source));
            unsafe {
                dispatch_async_f(
                    ptr::addr_of!(_dispatch_main_q),
                    context.cast(),
                    replace_callback,
                )
            };
        }
    }

    fn replace_on_main(source: Option<SoundSource>) {
        autoreleasepool(|| {
            ACTIVE_SOUND.with(|active| {
                if let Some(previous) = active.take() {
                    unsafe { (*previous).stop() };
                }
                play_or_default(
                    source,
                    |source| {
                        let sound = match source {
                            SoundSource::Wav(wav) => open_wav(wav),
                            SoundSource::File(path) => open_file(&path),
                        };
                        if let Some(sound) = sound
                            && unsafe { (*sound).play() } == YES
                        {
                            active.replace(Some(sound));
                            return true;
                        }
                        false
                    },
                    || unsafe { NSBeep() },
                );
            });
        });
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::{
        os::windows::ffi::OsStrExt,
        path::{Path, PathBuf},
        ptr,
        sync::Mutex,
    };

    use super::{SoundSource, play_or_default};

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(sound: *const u16, module: *mut core::ffi::c_void, flags: u32) -> i32;
        fn mciSendStringW(
            command: *const u16,
            output: *mut u16,
            length: u32,
            callback: *mut core::ffi::c_void,
        ) -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBeep(kind: u32) -> i32;
    }

    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;
    const PLAYBACK: &str = "matou_notif";
    const VALIDATION: &str = "matou_notif_validate";

    static PLAYING_FILE: Mutex<Option<PathBuf>> = Mutex::new(None);
    static VALIDATING: Mutex<()> = Mutex::new(());

    fn mci(command: &str) -> bool {
        send(command.encode_utf16())
    }

    fn send(command: impl IntoIterator<Item = u16>) -> bool {
        let command: Vec<_> = command.into_iter().chain([0]).collect();
        unsafe { mciSendStringW(command.as_ptr(), ptr::null_mut(), 0, ptr::null_mut()) == 0 }
    }

    fn open(path: &Path, alias: &str) -> bool {
        if !path.is_file() {
            return false;
        }
        let command = |device: &str| {
            let suffix = format!("\"{device} alias {alias}");
            send(
                "open \""
                    .encode_utf16()
                    .chain(path.as_os_str().encode_wide())
                    .chain(suffix.encode_utf16()),
            )
        };
        command("")
            || (path.extension().is_some_and(|ext| ext == "m4a") && command(" type MPEGVideo"))
    }

    pub(super) fn can_load(path: &Path) -> bool {
        let _guard = VALIDATING.lock().unwrap_or_else(|error| error.into_inner());
        open(path, VALIDATION) && mci("close matou_notif_validate")
    }

    pub(super) fn release_file(path: &Path) {
        let mut playing = PLAYING_FILE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if playing.as_deref() == Some(path) {
            mci("close matou_notif");
            *playing = None;
        }
    }

    pub(super) fn replace(source: Option<SoundSource>) {
        let mut playing = PLAYING_FILE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if playing.take().is_some() {
            mci("close matou_notif");
        }
        unsafe { PlaySoundW(ptr::null(), ptr::null_mut(), 0) };
        play_or_default(
            source,
            |source| match source {
                // OnceLock keeps the memory alive for the asynchronous WinMM player.
                SoundSource::Wav(wav) => unsafe {
                    PlaySoundW(
                        wav.as_ptr().cast(),
                        ptr::null_mut(),
                        SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
                    ) != 0
                },
                SoundSource::File(path) => {
                    if !open(&path, PLAYBACK) {
                        return false;
                    }
                    if mci("play matou_notif") {
                        *playing = Some(path);
                        true
                    } else {
                        mci("close matou_notif");
                        false
                    }
                }
            },
            || {
                unsafe { MessageBeep(0) };
            },
        );
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use super::SoundSource;
    use std::path::Path;

    pub(super) fn can_load(_: &Path) -> bool {
        false
    }
    pub(super) fn release_file(_: &Path) {}
    pub(super) fn replace(_: Option<SoundSource>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("matou-sounds-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn builtin_wavs_are_valid_pcm_and_nonempty() {
        for sound in &BUILTIN_SOUNDS[1..] {
            let wav = builtin_wav(sound.id).unwrap();
            assert_eq!(&wav[..4], b"RIFF");
            assert_eq!(&wav[8..16], b"WAVEfmt ");
            assert_eq!(&wav[20..24], &[1, 0, 1, 0]); // PCM, mono
            assert_eq!(&wav[24..28], &44_100u32.to_le_bytes());
            assert_eq!(&wav[34..36], &16u16.to_le_bytes());
            assert_eq!(&wav[36..40], b"data");
            assert_eq!(
                wav.len() - 44,
                u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize
            );
            assert_eq!(&wav[44..46], &[0, 0]);
            assert_eq!(&wav[wav.len() - 2..], &[0, 0]);
            assert!(wav[46..].iter().any(|&sample| sample != 0));
        }
    }

    #[test]
    fn load_recovers_from_missing_corrupted_and_stale_config() {
        let root = Fixture::new();
        let load = || NotificationSoundLibrary::load(Some(root.0.clone())).snapshot();
        assert_eq!(load().selected, SYSTEM_SOUND_ID);
        let config = root.0.join(CONFIG_FILE);
        for content in ["{", r#"{"selected":"unknown","customSounds":[]}"#] {
            fs::write(&config, content).unwrap();
            assert_eq!(load().selected, SYSTEM_SOUND_ID);
        }
        let directory = root.0.join(SOUNDS_DIR);
        fs::create_dir(&directory).unwrap();
        fs::write(
            directory.join("custom-kept.wav"),
            builtin_wav("chord").unwrap(),
        )
        .unwrap();
        fs::write(&config, r#"{
            "selected":"custom-missing",
            "customSounds":[
                {"id":"custom-missing","name":"Missing.wav","fileName":"custom-missing.wav","sizeBytes":1},
                {"id":"custom-kept","name":"Kept.wav","fileName":"custom-kept.wav","sizeBytes":1},
                {"id":"custom-outside","name":"Outside.json","fileName":"../notification-sound-config.json","sizeBytes":1}
            ]
        }"#).unwrap();
        let snapshot = load();
        assert_eq!(snapshot.selected, SYSTEM_SOUND_ID);
        assert_eq!(snapshot.custom_sounds.len(), 1);
        assert_eq!(snapshot.custom_sounds[0].id, "custom-kept");
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn import_rejects_unsupported_extension_oversized_and_invalid_audio() {
        let source = Fixture::new();
        let root = Fixture::new();
        let mut library = NotificationSoundLibrary::load(Some(root.0.clone()));
        assert!(library.select("chord"));
        for (name, error) in [
            ("sound.txt", ImportSoundError::UnsupportedFormat),
            ("big.wav", ImportSoundError::FileTooLarge),
            ("fake.mp3", ImportSoundError::InvalidAudio),
        ] {
            let path = source.0.join(name);
            if name == "big.wav" {
                fs::File::create(&path)
                    .unwrap()
                    .set_len(MAX_CUSTOM_SOUND_BYTES + 1)
                    .unwrap();
            } else {
                fs::write(&path, b"plain text").unwrap();
            }
            assert_eq!(library.import_from_path(&path), Err(error));
            assert_eq!(library.selected_id(), "chord");
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        }
    }

    #[test]
    fn missing_audio_plays_default_once() {
        let mut beeps = 0;
        play_or_default(
            Some(SoundSource::File(PathBuf::from("missing.wav"))),
            |source| {
                assert!(matches!(source, SoundSource::File(_)));
                false
            },
            || beeps += 1,
        );
        assert_eq!(beeps, 1);
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn import_select_persist_and_delete_round_trip() {
        let source = Fixture::new();
        let root = Fixture::new();
        let wav = builtin_wav("marimba").unwrap();
        let path = source.0.join("提示.WAV");
        fs::write(&path, wav).unwrap();
        let load = || NotificationSoundLibrary::load(Some(root.0.clone()));
        let sound = load().import_from_path(&path).unwrap();
        let copy = root.0.join(SOUNDS_DIR).join(&sound.file_name);
        drop(source);
        assert_eq!(fs::read(&copy).unwrap(), wav);
        let mut library = load();
        assert_eq!(library.snapshot().custom_sounds, [sound.clone()]);
        assert_eq!(library.selected_id(), sound.id);
        assert!(library.remove_custom(&sound.id));
        assert!(!copy.exists());
        assert_eq!(load().selected_id(), SYSTEM_SOUND_ID);
        assert!(load().snapshot().custom_sounds.is_empty());
    }
}
