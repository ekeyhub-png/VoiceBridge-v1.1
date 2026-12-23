//! Управление локальным Kokoro TTS-сервером.
//!
//! При старте VoiceBridge (если `tts.use_local_tts` и `tts.autostart_local_tts`)
//! проверяем порт из `tts.local_tts_url`:
//! - порт уже слушает кто-то другой (сервер запущен вручную) — ничего не делаем
//!   и не претендуем на его остановку;
//! - порт свободен — запускаем `python server.py` в фоне без окна консоли и
//!   привязываем процесс к Job Object с `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`:
//!   когда VoiceBridge завершается (штатно, taskkill или краш), ядро Windows
//!   закрывает последний хэндл Job-объекта и автоматически убивает Kokoro.
//!
//! Ручной запасной вариант остановки — `stop_kokoro.bat` в папке Kokoro.

use crate::config::TtsConfig;
use std::ffi::c_void;
use std::net::{SocketAddr, TcpStream};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::OnceLock;
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;

#[repr(C)]
#[derive(Clone, Copy)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

impl Default for JobObjectExtendedLimitInformation {
    fn default() -> Self {
        // SAFETY: структура состоит только из целых чисел и указателей, нулевое значение валидно.
        unsafe { std::mem::zeroed() }
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(
        h_job: *mut c_void,
        info_class: i32,
        lp_info: *mut c_void,
        cb_info: u32,
    ) -> i32;
    fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
}

struct JobGuard {
    handle: *mut c_void,
}

// Хэндл Job-объекта можно передавать между потоками (используется только как хранилище до конца процесса).
unsafe impl Send for JobGuard {}
unsafe impl Sync for JobGuard {}

impl Drop for JobGuard {
    fn drop(&mut self) {
        // При закрытии последнего хэндла Job-объекта с LIMIT_KILL_ON_JOB_CLOSE
        // все процессы внутри него завершаются (в т.ч. при крахе VoiceBridge).
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

static JOB_GUARD: OnceLock<JobGuard> = OnceLock::new();

fn create_kill_on_close_job() -> Option<&'static JobGuard> {
    if let Some(g) = JOB_GUARD.get() {
        return Some(g);
    }
    unsafe {
        let handle = CreateJobObjectW(ptr::null_mut(), ptr::null());
        if handle.is_null() {
            return None;
        }
        let mut info = JobObjectExtendedLimitInformation::default();
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            handle,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
            &mut info as *mut _ as *mut c_void,
            std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
        );
        if ok == 0 {
            CloseHandle(handle);
            return None;
        }
        let _ = JOB_GUARD.set(JobGuard { handle });
        JOB_GUARD.get()
    }
}

/// Разбирает локальный адрес `host:port` из URL локального TTS и определяет,
/// является ли хост локальным (autostart имеет смысл только для localhost).
fn local_addr_from_url(url: &str) -> Option<SocketAddr> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let host_port = rest.split('/').next().unwrap_or(rest);
    let host_port = host_port.rsplit('@').next().unwrap_or(host_port);
    let (host, port_str) = if host_port.starts_with('[') {
        // IPv6: [::1]:8880
        let end = host_port.find(']')?;
        (&host_port[..=end], host_port[end + 1..].strip_prefix(':')?)
    } else if let Some(idx) = host_port.rfind(':') {
        (&host_port[..idx], &host_port[idx + 1..])
    } else {
        (host_port, "8880")
    };
    let host_lower = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    let is_local = matches!(host_lower.as_str(), "127.0.0.1" | "localhost" | "::1");
    if !is_local {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    Some(SocketAddr::from(([127, 0, 0, 1], port)))
}

fn port_is_open(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

fn default_python_in(workdir: &Path) -> PathBuf {
    workdir.join("venv").join("Scripts").join("python.exe")
}

/// Запускает Kokoro-сервер как дочерний процесс VoiceBridge, если это нужно.
/// Сервер нужен и для локальной озвучки перевода (`use_local_tts`), и для кнопки
/// «Озвучка» субтитров (kokoro-ru), поэтому достаточно `autostart_local_tts`.
/// Ошибки только логируются: VoiceBridge продолжит работу и уйдёт на Edge/Google TTS.
pub fn maybe_start(tts: &TtsConfig) {
    if !tts.autostart_local_tts {
        return;
    }
    let Some(addr) = local_addr_from_url(&tts.local_tts_url) else {
        tracing::info!(
            "Локальный TTS: URL '{}' не локальный — автозапуск Kokoro пропущен",
            tts.local_tts_url
        );
        return;
    };
    if port_is_open(addr) {
        tracing::info!(
            "Локальный TTS: {} уже слушает (сервер запущен вручную) — не запускаем свой и не будем его останавливать",
            addr
        );
        return;
    }

    let workdir = if tts.local_tts_workdir.trim().is_empty() {
        PathBuf::from(r"C:\Tools\kokoro-tts")
    } else {
        PathBuf::from(tts.local_tts_workdir.trim())
    };
    let python = if tts.local_tts_python.trim().is_empty() {
        default_python_in(&workdir)
    } else {
        PathBuf::from(tts.local_tts_python.trim())
    };
    if !workdir.is_dir() {
        tracing::warn!(
            "Локальный TTS: папка Kokoro '{}' не найдена — автозапуск пропущен",
            workdir.display()
        );
        return;
    }
    if !python.is_file() {
        tracing::warn!(
            "Локальный TTS: Python для Kokoro '{}' не найден — автозапуск пропущен",
            python.display()
        );
        return;
    }
    let args: Vec<String> = if tts.local_tts_args.trim().is_empty() {
        vec!["server.py".to_string()]
    } else {
        tts.local_tts_args
            .split_whitespace()
            .map(|s| s.to_string())
            .collect()
    };

    let mut cmd = Command::new(&python);
    cmd.args(&args)
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .creation_flags(CREATE_NO_WINDOW);

    match cmd.spawn() {
        Ok(child) => {
            let assigned = match create_kill_on_close_job() {
                Some(job) => {
                    let ok = unsafe {
                        AssignProcessToJobObject(job.handle, child.as_raw_handle() as *mut c_void)
                    };
                    if ok == 0 {
                        tracing::warn!(
                            "Локальный TTS: не удалось привязать Kokoro к Job Object ({}), при краше VoiceBridge сервер не завершится автоматически",
                            std::io::Error::last_os_error()
                        );
                        false
                    } else {
                        true
                    }
                }
                None => {
                    tracing::warn!(
                        "Локальный TTS: не удалось создать Job Object ({})",
                        std::io::Error::last_os_error()
                    );
                    false
                }
            };
            tracing::info!(
                "Локальный TTS: запущен Kokoro PID={} (job_crash_guard={})",
                child.id(),
                assigned
            );
            // Child можно дропнуть: на Windows это лишь закрывает хэндлы процесса,
            // сам процесс продолжает жить внутри Job Object до выхода VoiceBridge.
        }
        Err(e) => {
            tracing::warn!(
                "Локальный TTS: не удалось запустить '{}' в '{}': {}",
                python.display(),
                workdir.display(),
                e
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::local_addr_from_url;
    use std::net::SocketAddr;

    #[test]
    fn parses_local_urls() {
        assert_eq!(
            local_addr_from_url("http://127.0.0.1:8880/v1/audio/speech"),
            Some(SocketAddr::from(([127, 0, 0, 1], 8880)))
        );
        assert_eq!(
            local_addr_from_url("http://localhost:9000"),
            Some(SocketAddr::from(([127, 0, 0, 1], 9000)))
        );
        assert_eq!(
            local_addr_from_url("http://[::1]:8880/v1"),
            Some(SocketAddr::from(([127, 0, 0, 1], 8880)))
        );
        assert_eq!(local_addr_from_url("http://192.168.1.5:8880"), None);
        assert_eq!(
            local_addr_from_url("http://example.com:8880"),
            None
        );
        assert_eq!(
            local_addr_from_url("http://127.0.0.1/v1/audio/speech"),
            Some(SocketAddr::from(([127, 0, 0, 1], 8880)))
        );
    }
}
