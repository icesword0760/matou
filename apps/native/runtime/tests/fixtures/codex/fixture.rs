use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
include!("peer.rs");
const STARTUP: Duration = Duration::from_millis(750);

struct Fixture {
    dir: PathBuf,
    spec: StartSpec,
    launch: CodexLaunch,
}

impl Fixture {
    fn new(scenario: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "matou-codex-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&dir).unwrap();
        // Node's process.cwd() does not include the Windows verbatim prefix.
        #[cfg(not(windows))]
        let dir = dir.canonicalize().unwrap();
        #[cfg(windows)]
        let dir = std::path::absolute(dir).unwrap();
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|path| path.join(if cfg!(windows) { "node.exe" } else { "node" }))
            .find(|path| path.is_absolute() && path.is_file())
            .expect("node on PATH for the offline fixture");
        let launch = CodexLaunch {
            executable: node,
            args: vec![write_codex_peer(&dir).unwrap()],
            env: BTreeMap::from([
                // Node on Windows needs SystemRoot to initialize its OS random source.
                #[cfg(windows)]
                ("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap()),
                ("MATOU_CODEX_SCENARIO".into(), scenario.into()),
                (
                    "MATOU_CODEX_LOG".into(),
                    dir.join("wire.jsonl").into_os_string(),
                ),
            ]),
            inherit_env: false,
            ..Default::default()
        };
        Self {
            spec: StartSpec {
                provider: ProviderId::Codex,
                card_id: dir.file_name().unwrap().to_string_lossy().into_owned(),
                generation: 4,
                cwd: dir.clone(),
            },
            dir,
            launch,
        }
    }

    fn adapter(&self) -> CodexAdapter {
        CodexAdapter::new(self.launch.clone(), self.spec.clone()).with_timeouts(STARTUP, STARTUP)
    }

    fn log(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("wire.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
