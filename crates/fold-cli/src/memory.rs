use std::ffi::{CStr, c_char, c_void};
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::Duration;

use fold_core::Clock;
use fold_daemon::jobs::Schedule;
use tikv_jemalloc_sys::mallctl;
use tikv_jemallocator::Jemalloc;

/// The release is a static musl binary, and musl's own allocator holds one lock for every thread, so parallel requests wait on each other. On Linux the crate feature `unprefixed_malloc_on_supported_platforms` also gives jemalloc the C names `malloc`, `free` and the rest of that family, so SQLite and zstd use it too, and SQLite's caches are in the bytes that [`log`] reports. On macOS the C libraries keep the system's allocator.
#[global_allocator]
static ALLOCATOR: Jemalloc = Jemalloc;

/// Freed pages go back to the system a second after their last use. By default jemalloc makes four arenas for each processor, and each arena keeps its own partly used pages, so a large machine would hold more memory for the same data.
const OPTIONS: &CStr = c"narenas:8,dirty_decay_ms:1000";

/// jemalloc reads this symbol at the first allocation, before `main`. It has the prefix of jemalloc's other names where they have one, and under a wrong name jemalloc would run with its defaults and say nothing.
#[cfg_attr(target_os = "macos", unsafe(export_name = "_rjem_malloc_conf"))]
#[cfg_attr(not(target_os = "macos"), unsafe(export_name = "malloc_conf"))]
// SAFETY: the pointer comes from a NUL-terminated string with static storage, which nothing writes.
static MALLOC_CONF: Option<&'static c_char> = Some(unsafe { &*OPTIONS.as_ptr() });

/// Decays the freed pages of every arena; 4096 is `MALLCTL_ARENAS_ALL`.
const DECAY: &CStr = c"arena.4096.decay";

/// How often [`keep`] gives memory back.
const RELEASE_TICK: Duration = Duration::from_secs(5);

const LOG_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Starts the thread that gives freed memory back to the system while the daemon is idle and logs its memory use each hour. jemalloc gives pages back only when a thread allocates or frees, and macOS has none of its background threads, so without this an idle daemon would hold what its last burst of requests used. It is a thread of its own, because a task would wake a thread of the blocking pool at each tick and keep the threads of a burst alive.
pub(crate) fn keep(clock: Arc<dyn Clock>) {
    let started = std::thread::Builder::new()
        .name("memory".to_owned())
        .spawn(move || {
            let mut due = Schedule::starting_at(clock.now(), LOG_INTERVAL);
            loop {
                std::thread::sleep(RELEASE_TICK);
                release();
                if due.take_due(clock.now()) {
                    log();
                }
            }
        });
    if let Err(error) = started {
        tracing::warn!(%error, "the memory thread did not start; an idle daemon keeps freed memory");
    }
}

fn log() {
    tracing::info!(
        allocator_used_bytes = statistic(c"stats.allocated"),
        allocator_resident_bytes = statistic(c"stats.resident"),
        process_resident_bytes = process_resident(),
        "memory use of the daemon"
    );
}

fn release() {
    // SAFETY: the name is NUL-terminated, and this control takes and gives no value.
    unsafe { mallctl(DECAY.as_ptr(), null_mut(), null_mut(), null_mut(), 0) };
}

/// A `size_t` statistic of jemalloc as it is now, or `None` when jemalloc does not have it.
fn statistic(name: &CStr) -> Option<usize> {
    let mut epoch = 1_u64;
    // SAFETY: the name is NUL-terminated, and `epoch` takes a `uint64_t` of the size given. The write makes jemalloc collect its statistics again.
    unsafe {
        mallctl(
            c"epoch".as_ptr(),
            null_mut(),
            null_mut(),
            (&raw mut epoch).cast::<c_void>(),
            size_of::<u64>(),
        )
    };
    let mut value = 0_usize;
    let mut size = size_of::<usize>();
    // SAFETY: the name is NUL-terminated, and jemalloc writes at most `size` bytes to `value`; it refuses a statistic of another size.
    let refused = unsafe {
        mallctl(
            name.as_ptr(),
            (&raw mut value).cast::<c_void>(),
            &raw mut size,
            null_mut(),
            0,
        )
    };
    (refused == 0).then_some(value)
}

#[cfg(target_os = "linux")]
fn process_resident() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib * 1024)
}

#[cfg(target_os = "macos")]
fn process_resident() -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = libc::c_int::try_from(size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: the buffer is a `proc_taskinfo` of the size given, and `getpid` has no preconditions.
    let written = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast::<c_void>(),
            size,
        )
    };
    // SAFETY: the call filled the whole structure.
    (written == size).then(|| unsafe { info.assume_init() }.pti_resident_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jemalloc_takes_the_options_and_gives_every_logged_number() {
        let mut arenas = 0_u32;
        let mut size = size_of::<u32>();
        // SAFETY: the name is NUL-terminated, and `opt.narenas` is an `unsigned` of the size given.
        let refused = unsafe {
            mallctl(
                c"opt.narenas".as_ptr(),
                (&raw mut arenas).cast::<c_void>(),
                &raw mut size,
                null_mut(),
                0,
            )
        };
        assert_eq!(
            (refused, arenas),
            (0, 8),
            "the linker kept jemalloc's own symbol"
        );
        let held = vec![1_u8; 8 << 20];
        let used = statistic(c"stats.allocated").unwrap();
        assert!(used >= held.len());
        assert!(statistic(c"stats.resident").unwrap() >= used);
        assert!(process_resident().unwrap() >= held.len() as u64);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_c_libraries_allocate_from_jemalloc() {
        const SIZE: usize = 64 << 20;
        let before = statistic(c"stats.allocated").unwrap();
        // SAFETY: `malloc` has no preconditions.
        let held = std::hint::black_box(unsafe { libc::malloc(SIZE) });
        let used = statistic(c"stats.allocated").unwrap();
        // SAFETY: the pointer comes from `malloc` and is not used again.
        unsafe { libc::free(held) };
        assert!(used >= before + SIZE / 2, "{before} then {used}");
    }

    #[test]
    fn a_release_gives_freed_pages_back_without_another_allocation() {
        let freed = vec![1_u8; 64 << 20];
        drop(freed);
        let limit = std::time::Instant::now() + Duration::from_secs(20);
        while statistic(c"stats.resident").unwrap()
            > (48 << 20) + statistic(c"stats.allocated").unwrap()
        {
            assert!(std::time::Instant::now() < limit, "the freed pages stayed");
            std::thread::sleep(Duration::from_millis(200));
            release();
        }
    }
}
