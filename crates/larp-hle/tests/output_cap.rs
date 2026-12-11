//! The output size cap (`LARP_RESOLUTION_MAX`) through the title's settings
//! apply, end to end. Its own test binary: it sets process environment
//! variables and the settings module's process-wide state.

use larp_game::settings::BLOCK_SIZE;
use larp_hle::settings::{applying, load, on_output};

fn block_with(w: u32, h: u32) -> Vec<u8> {
    let mut b = vec![0u8; BLOCK_SIZE];
    b[0x654..0x658].copy_from_slice(&w.to_le_bytes());
    b[0x658..0x65C].copy_from_slice(&h.to_le_bytes());
    b
}

fn out(b: &[u8]) -> (u32, u32) {
    (
        u32::from_le_bytes(b[0x654..0x658].try_into().unwrap()),
        u32::from_le_bytes(b[0x658..0x65C].try_into().unwrap()),
    )
}

#[test]
fn a_saved_size_larger_than_the_cap_is_held_to_it_and_a_smaller_one_stays() {
    // SAFETY: the only test in this binary; nothing else reads the environment meanwhile.
    unsafe {
        std::env::remove_var("LARP_RESOLUTION");
        std::env::set_var("LARP_RESOLUTION_MAX", "2560x1440");
    }
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let told = seen.clone();
    on_output(move |w, h| told.lock().unwrap().push((w, h)));
    let dir = std::env::temp_dir().join(format!("nohitch-output-cap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    load(dir.join("settings.ini"));

    // The title's first apply carries its saved 4K: held to the cap, and the
    // back-buffer sizing is told the capped size. The separate UI overlay
    // plane stays ON at the run's own output size (not 4K) so DLSS/FSR FG keep
    // a clean HUD-less scene plane while resampling zero times.
    let mut first = block_with(3840, 2160);
    // SAFETY: a block of BLOCK_SIZE writable bytes, ours alone.
    unsafe { applying(first.as_mut_ptr()) };
    assert_eq!(out(&first), (2560, 1440));
    assert_eq!(first[0x638], 1, "separate UI overlay plane must stay ON at non-4K for clean FG hudless");
    assert_eq!(
        (
            u32::from_le_bytes(first[0x63C..0x640].try_into().unwrap()),
            u32::from_le_bytes(first[0x640..0x644].try_into().unwrap()),
        ),
        (2560, 1440)
    );
    assert_eq!(*seen.lock().unwrap(), vec![(2560, 1440)]);

    // A later apply carrying 4K again is held too.
    let mut later = block_with(3840, 2160);
    // SAFETY: as above.
    unsafe { applying(later.as_mut_ptr()) };
    assert_eq!(out(&later), (2560, 1440));

    // A smaller size stays as it is.
    let mut smaller = block_with(1920, 1080);
    // SAFETY: as above.
    unsafe { applying(smaller.as_mut_ptr()) };
    assert_eq!(out(&smaller), (1920, 1080));

    let _ = std::fs::remove_dir_all(&dir);
}
