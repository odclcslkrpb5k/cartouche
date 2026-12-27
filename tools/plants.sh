# shellcheck shell=bash
# shellcheck disable=SC2329 # prove-checks calls each function by its name
# The planted bugs, one function each, run at the top of a copy of the tree; tools/plants.txt says
# which gate step must catch each and what it must say. Sourced: definitions only.

# --- structure -----------------------------------------------------------------------------
# Necessary unsafe, not an empty block: an empty `unsafe {}` fails through unused_unsafe whether
# or not the policy holds, so it proves nothing (Rust appendix).
plant_unsafe_call() {
  printf '\n/// # Safety\n/// None.\npub unsafe fn raw() {}\npub fn planted() {\n    // SAFETY: none needed.\n    unsafe { raw() }\n}\n' \
    >> crates/pipeline/src/plan.rs
}
# The gate no longer takes its lock, so a second one could run beside it.
plant_two_gates_at_once() {
  sed -i '/^flock -w 60 9 /d' check
}
plant_errexit_lost_in_substitution() {
  sed -i '/^shopt -s inherit_errexit$/d' tools/wait-for
}
plant_named_file_missing() {
  printf '\n// As tools/gone-away does.\n' >> crates/app/src/args.rs
}
# No crate is young when it is wanted, so the limit moves, and what was noted before is not read.
plant_young_locked_version() {
  # shellcheck disable=SC2016 # written into crate-ages, and run there
  sed -i 's/^MIN_DAYS=7$/MIN_DAYS=99999/; s/^seen=.*/seen=$(mktemp)/' tools/crate-ages
}
plant_test_never_ends() {
  sed -i 's/^        assert_eq!(super::threads().get(), cores.min(4));$/&\n        loop {\n            std::hint::spin_loop();\n        }/' \
    crates/format/src/threads.rs
}
plant_script_unwrapped() {
  sed -i '/^{$/d; /^}$/d' tools/wait-for
}
plant_unsafe_exception() {
  printf '\n#[expect(unsafe_code, reason = "planted")]\npub fn planted() {}\n' >> crates/app/src/args.rs
}
plant_no_panic_block_weakened() {
  sed -i '/^    clippy::arithmetic_side_effects,$/d' crates/pipeline/src/lib.rs
}
plant_crate_without_workspace_lints() {
  perl -0777 -i -pe 's/\n\[lints\]\nworkspace = true\n/\n/' crates/format-qoi/Cargo.toml
}
plant_crate_not_in_default_members() {
  sed -i '/^    "crates\/metadata",$/d' Cargo.toml
}
plant_member_profile() {
  printf '\n[profile.release]\noverflow-checks = false\n' >> crates/app/Cargo.toml
}
plant_inexact_pin() {
  sed -i 's/^proptest = { version = "=1.12.0"/proptest = { version = "1.12.0"/' Cargo.toml
}
plant_member_own_version() {
  sed -i 's/^proptest.workspace = true$/proptest = "1"/' crates/format/Cargo.toml
}
# The structure step runs before the compiler, so the missing dependency never matters.
plant_x11rb_outside_display() {
  printf '\npub fn planted() -> u32 {\n    x11rb::NONE\n}\n' >> crates/app/src/args.rs
}
plant_expired_waiver() {
  sed -i 's/^ignore = \[\]$/ignore = [\n    { id = "RUSTSEC-2020-0071", reason = "expires 2020-01-01: planted" },\n]/' deny.toml
}
# proptest contains unsafe and is in the lockfile (a dev-dependency), so --locked holds once the
# workspace edges are updated; linking it into the binary must wait for a review.
plant_unreviewed_shipped_dependency() {
  sed -i 's/^cartouche-pipeline.workspace = true$/cartouche-pipeline.workspace = true\nproptest.workspace = true/' \
    crates/app/Cargo.toml
  cargo update --workspace --quiet
}
plant_lockfile_drift() {
  sed -i 's/^proptest = { version = "=1.12.0"/proptest = { version = "=1.11.0"/' Cargo.toml
}

# --- text and scripts ----------------------------------------------------------------------
plant_hidden_character() {
  printf '\n// planted\xe2\x80\x8b here\n' >> crates/format/src/lib.rs
}
# Behind a file that is not valid UTF-8 and is scanned first (Jackstay: a decoding scanner died
# there, unseen, and passed everything after it).
plant_hidden_character_after_latin1() {
  printf 'caf\xe9\n' > aaa-latin1.txt
  plant_hidden_character
}
# A NUL makes git call the file binary; binary image fixtures are skipped by the scan, and a
# source file must not slip through the same door.
plant_nul_in_source() {
  printf '\n// planted\0 here\n' >> crates/format/src/lib.rs
}
plant_unquoted_shell_variable() {
  # Inside the braces: after them, the structure step refuses the script first (SH-14).
  # shellcheck disable=SC2016 # the $1 is the planted bug
  sed -i 's/^shopt -s inherit_errexit$/&\nls $1/' tools/wait-for
}
# The hook's bypass pattern made to match nothing; the script stays shellcheck-clean.
plant_push_guard_allows_no_verify() {
  sed -i "s/^no_verify=.*/no_verify='^planted-never-matches\$'/" .claude/hooks/guard-push
}

# The background is the margin colour before the window manager has shown the window.
plant_margin_before_first_paint() {
  sed -i 's/^        shown.background = Background::FirstFrame;$/&\n        self.settle_background(shown)?;/' crates/display/src/x11.rs
}

# The names in a commit's message are looked for, and it is taken all the same.
plant_name_guard_takes_messages() {
  # shellcheck disable=SC2016 # the hook's own text, not ours to expand
  sed -i 's/ guard check --message "$1"$/& || true/' .githooks/commit-msg
}

# --- format and lints ----------------------------------------------------------------------
plant_unformatted() {
  printf '\npub fn   planted( ) {}\n' >> crates/format/src/lib.rs
}
plant_indexing_in_pipeline() {
  printf '\n#[must_use]\npub fn planted(v: &[u32]) -> u32 {\n    v[0]\n}\n' >> crates/pipeline/src/plan.rs
}
# Two unbounded operands: clippy knows `u32::from(byte) + 1` cannot overflow and lets it pass.
plant_arithmetic_in_pipeline() {
  printf '\n#[must_use]\npub fn planted(a: u32, b: u32) -> u32 {\n    a + b\n}\n' >> crates/pipeline/src/plan.rs
}
plant_unwrap_in_format() {
  printf '\n#[must_use]\npub fn planted(v: Option<u32>) -> u32 {\n    v.unwrap()\n}\n' >> crates/format/src/size.rs
}
plant_dbg_in_test() {
  printf '\n#[test]\nfn planted() {\n    dbg!(1);\n}\n' >> crates/format/tests/orientation_props.rs
}
plant_println_in_app() {
  sed -i 's/^fn main() -> ExitCode {$/fn main() -> ExitCode {\n    println!("planted");/' crates/app/src/main.rs
}
plant_stdout_outside_output() {
  printf '\n#[expect(dead_code, reason = "planted")]\nfn planted() -> std::io::Stdout {\n    std::io::stdout()\n}\n' \
    >> crates/app/src/args.rs
}
plant_misspelled_lint() {
  sed -i 's/^dbg_macro = "deny"$/dbg_macroo = "deny"/' Cargo.toml
}
plant_lint_without_canary() {
  sed -i 's/^dbg_macro = "deny"$/dbg_macro = "deny"\nexit = "deny"/' Cargo.toml
}
plant_lint_group_without_priority() {
  sed -i 's/^pedantic = { level = "deny", priority = -1 }$/pedantic = "deny"/' Cargo.toml
}

# --- dependencies --------------------------------------------------------------------------
# option-ext is MPL-2.0, not allowed. A plain `cargo deny check licenses` passes it as a
# dev-dependency (exit 0, cargo-deny 0.20.2); the whole-graph check must refuse it.
plant_disallowed_license_in_dev_dependency() {
  sed -i 's/^proptest = { version = "=1.12.0", default-features = false, features = \["std"\] }$/&\noption-ext = "=0.2.0"/' Cargo.toml
  sed -i 's/^proptest.workspace = true$/proptest.workspace = true\noption-ext.workspace = true/' crates/format/Cargo.toml
  cargo generate-lockfile --quiet
}
# time 0.1.45 carries RUSTSEC-2020-0071.
plant_advisory_in_dev_dependency() {
  sed -i 's/^proptest = { version = "=1.12.0", default-features = false, features = \["std"\] }$/&\ntime = "=0.1.45"/' Cargo.toml
  sed -i 's/^proptest.workspace = true$/proptest.workspace = true\ntime.workspace = true/' crates/format/Cargo.toml
  cargo generate-lockfile --quiet
}
plant_stale_third_party_notices() {
  sed -i 's/^# Third-party notices$/# Third party notices/' THIRD-PARTY-NOTICES.md
}

# A second commit of a git crate beside the pinned one: cargo builds both without complaint.
plant_git_crate_twice() {
  sed -i 's|^paranoid-jpeg = |paranoid-pixels-old = { package = "paranoid-pixels", git = "https://github.com/odclcslkrpb5k/paranoid-codecs", rev = "c385949be3e1580d77060c05df9f3afecfbe32e3" }\nparanoid-jpeg = |' Cargo.toml
  sed -i 's/^paranoid-jpeg.workspace = true$/paranoid-jpeg.workspace = true\nparanoid-pixels-old.workspace = true/' \
    crates/format-jpeg/Cargo.toml
  cargo update --quiet -p paranoid-pixels-old 2>/dev/null || cargo update --quiet --workspace
}

# --- the decode helper (docs/plan.md §7) ----------------------------------------------------
# The helper cannot be found: the viewer quietly decodes in a thread, which only the gate's
# decoder=helper check notices.
plant_helper_not_started() {
  sed -i 's|Command::new(std::env::current_exe()?)|Command::new(std::path::PathBuf::from("/nonexistent/cartouche"))|' \
    crates/app/src/helper.rs
}
# Dropping a helper no longer kills it: a hung helper would hang the viewer.
plant_helper_kill_disabled() {
  sed -i 's/^        drop(child.kill());$/        let _not_killed = child.id();/' crates/app/src/helper.rs
}
# The codec stops refusing trailing bytes.
plant_helper_codec_accepts_trailing_bytes() {
  sed -i 's/self.0.is_empty().then_some(value)/(self.0.len() < usize::MAX).then_some(value)/' \
    crates/app/src/helper.rs
}

# --- decoders ---------------------------------------------------------------------------------
# The scale chosen by one axis (the height) alone: a one-pixel-high image meets any height, so
# the conformance suite's thin fixtures must catch it (M2 review, M3 fuzzing).
plant_jpeg_one_axis_scale() {
  sed -i 's/^    Scale::covering((w, h), hint.width().min(w), hint.height().min(h))$/    Scale::covering((w, h), 1, hint.height().min(h))/' \
    crates/format-jpeg/src/lib.rs
}

# A damaged JPEG shown with its missing part mid-grey, and nothing saying so.
plant_jpeg_partial_unmarked() {
  sed -i 's/^        if complete { Ok(raster) } else { raster.cut_short() }$/        if complete || raster.size.pixels() > 0 { Ok(raster) } else { raster.cut_short() }/' crates/format-jpeg/src/lib.rs
}

# The image centred by its stored size, not its shown size: right for half the orientations.
plant_placement_uses_stored_axes() {
  sed -i 's/^            centre(plan.window.width(), plan.image.width()),$/            centre(plan.window.width(), stored_target(plan.image, orientation).width()),/' crates/pipeline/src/render.rs
  sed -i 's/^            centre(plan.window.height(), plan.image.height()),$/            centre(plan.window.height(), stored_target(plan.image, orientation).height()),/' crates/pipeline/src/render.rs
}

# --- M3: our own decoders --------------------------------------------------------------------
# TGA (no magic) matched by its header alone, with no extension: it would claim stray files.
plant_tga_by_content() {
  sed -i 's/^            Self::Extension(..) => false,$/            Self::Extension(_, check) => check(head),/' crates/format/src/image.rs
}

# ICO ignores the size hint and decodes the largest entry.
plant_ico_ignores_hint() {
  sed -i 's/^        picture(data, Some(hint), limits)$/        picture(data, data.is_empty().then_some(hint), limits)/' \
    crates/format-ico/src/lib.rs
}

# GIF: a first frame past the logical screen is cut instead of growing the canvas.
plant_gif_canvas_not_grown() {
  sed -i 's/    Size::new(u32::from(screen.0).max(right), u32::from(screen.1).max(bottom))/    Size::new(u32::from(screen.0).max(right.min(1)), u32::from(screen.1).max(bottom.min(1)))/' \
    crates/format-gif/src/lib.rs
}

# A new way to panic that the lints allow: std's RefCell, borrowed twice (AD-2).
plant_new_panic_site() {
  sed -i 's/^#\[cfg(test)\]$/#[must_use]\npub fn planted(v: \&std::cell::RefCell<u8>) -> u8 {\n    let a = v.borrow_mut();\n    let b = v.borrow_mut();\n    a.wrapping_add(*b)\n}\n\n#[cfg(test)]/' crates/format-qoi/src/lib.rs
}

# A decoder reads the environment (CD-6).
plant_decoder_reads_env() {
  sed -i 's/^#\[cfg(test)\]$/#[must_use]\npub fn planted() -> bool {\n    std::env::var("HOME").is_ok()\n}\n\n#[cfg(test)]/' crates/format-qoi/src/lib.rs
}

# A decoder crate linted by the root clippy.toml, which allows files, clocks and threads.
plant_decoder_lint_unlinked() {
  rm crates/format-qoi/clippy.toml
}

# A literal constant with no comment saying what it is (CD-9).
plant_constant_unexplained() {
  sed -i 's/^#\[cfg(test)\]$/pub const PLANTED: u32 = 12_345;\n\n#[cfg(test)]/' crates/format-qoi/src/lib.rs
}

# GIF: a frame cut short is refused, though part of it can be read.
plant_gif_partial_refused() {
  sed -i 's/^        let frame = if first { frame } else { whole(frame)? };$/        let frame = if first { whole(frame)? } else { frame };/' crates/format-gif/src/lib.rs
}

# WebP claimed on RIFF alone: WAV and AVI files would be sent to the WebP decoder.
plant_webp_riff_only() {
  sed -i 's/head.starts_with(b"RIFF") \&\& head.get(8..12) == Some(b"WEBP".as_slice())/head.starts_with(b"RIFF") || head.get(8..12) == Some(b"WEBP".as_slice())/' \
    crates/format-webp/src/lib.rs
}

# A damaged TIFF shown with a strip missing, and nothing saying so.
plant_tiff_partial_unmarked() {
  sed -i 's/^        if image.complete { Ok(raster) } else { raster.cut_short() }$/        if raster.size.pixels() > 0 { Ok(raster) } else { raster.cut_short() }/' crates/format-tiff/src/lib.rs
}

# SVG claimed when any element is first (an HTML page holding an <svg> would be drawn).
plant_svg_any_root() {
  sed -i 's/^            return local == b"svg";$/            return local == b"svg" || local == b"html";/' crates/format-svg/src/lib.rs
}

# SVGZ inflated without its cap: a small file becomes gigabytes.
plant_svgz_uncapped() {
  sed -i 's/^    if u64::try_from(out.len()).unwrap_or(u64::MAX) > cap {$/    if u64::try_from(out.len()).unwrap_or(u64::MAX) > cap.saturating_mul(1000) {/' \
    crates/format-svg/src/lib.rs
}

# A sound SVG that links to another file is refused as damaged (11 of Inkscape's icons, 2026-12-23).
plant_svg_left_out_refused() {
  sed -i 's/^        if image.missing.damaged {$/        if !image.complete {/' crates/format-svg/src/lib.rs
}

# And one shown is called damaged in the title.
plant_svg_left_out_called_damaged() {
  sed -i 's/^const LEFT_OUT: \&str = "shown in part";$/const LEFT_OUT: \&str = "damaged, in part";/' crates/app/src/decode.rs
}

# The search for characters no font has goes on for as long as the file asks: a minute for 9 kB.
plant_svg_font_search_unbounded() {
  sed -i 's/filter(|&n| n <= MAX_OPENED)/filter(|\&n| n > 0 || n <= MAX_OPENED)/' crates/format-svg/src/fonts.rs
}

# A character the asked font lacks is looked for in no other.
plant_svg_no_other_font() {
  sed -i 's/^        read(found?)$/        read(found.filter(|_| asked.weight == 0)?)/' crates/format-svg/src/fonts.rs
}

# The error frame without its logo (plan §4.6): no logo ever fits.
plant_error_logo_missing() {
  sed -i 's/^    let room = window.width().min(window.height()).saturating_sub(32);$/    let room = window.width().min(window.height()).saturating_sub(100_000);/' \
    crates/pipeline/src/pattern.rs
}

# M4: r turns the wrong way (and the unit test's own expectation is planted to match, so only
# the pixel probe's independent reference can catch it).
plant_rotate_wrong_way() {
  sed -i 's/^            Self::RotateClockwise => view.rotate_cw(),$/            Self::RotateClockwise => view.rotate_cw().rotate_cw().rotate_cw(),/' crates/app/src/keys.rs
  sed -i 's/        assert_eq!(view(0x72), Some(Orientation::Rotate90), "r");/        assert_eq!(view(0x72), Some(Orientation::Rotate270), "r");/' crates/app/src/keys.rs
}

# M4: a view key re-renders but the new frame is never presented.
plant_view_never_presented() {
  sed -i 's/^        display.present(shown, frame)?;$/        drop(frame);/' crates/app/src/view.rs
}

# M4b: newly exposed area during a resize is not the margin colour (it must be, plan §4.2).
plant_resize_exposes_wrong_colour() {
  sed -i 's/^        let pixel = u32::from_le_bytes(self.layout.encode(r, g, b));$/        let pixel = u32::from_le_bytes(self.layout.encode(r, g, b)) | 0x00ff_00ff;/' \
    crates/display/src/x11.rs
}

# M4b: a resize is ignored; the old frame stays at the old size.
plant_resize_ignored() {
  # Joined to the arm that ignores events: an arm of its own would match that one's body,
  # which clippy refuses before the flicker gate runs.
  sed -i -e '/^            UiEvent::Resized(_) => return Ok(Step::Redraw),$/d' \
    -e 's/^            UiEvent::Press { .. } | UiEvent::Release { .. } => None,$/            UiEvent::Press { .. } | UiEvent::Release { .. } | UiEvent::Resized(_) => None,/' \
    crates/app/src/view.rs
}

# M4c: fullscreen asked for without pre-staging its frame: the resize shows the old picture.
plant_fullscreen_not_prestaged() {
  sed -i 's/^            .background_pixmap(pixmap)$/            .background_pixmap(x11rb::NONE)/' crates/display/src/x11.rs
}

# M4d: zoom about the window's centre whatever the pointer: `1` shows the wrong crop.
plant_zoom_ignores_pointer() {
  sed -i 's/^            let at = display.pointer(shown)?;$/            let at = display.pointer(shown)?.filter(|_| shown.size().width() == 0);/' crates/app/src/view.rs
}

# M4d: never decode above the window's size: a zoom past it upscales a small raster.
plant_zoom_decodes_window_size() {
  sed -i 's/^            let full = orientation.display_size(info.stored);$/            let full = params.plan.window;/' crates/app/src/decode.rs
}

# M4d: zoomed pixels always filtered, never nearest: 400% is no longer crisp blocks.
plant_zoom_never_nearest() {
  sed -i 's|fx <= 1.0 / 3.0)|fx < 0.0)|' crates/pipeline/src/render.rs
}

# M4d: actual size has no key.
plant_actual_size_key_missing() {
  sed -i 's/^        (0x31 | 0xffb1 | 0xff9c, false) => Some(Action::ActualSize),$/        (0xffb1 | 0xff9c, false) => Some(Action::ActualSize),/' crates/app/src/keys.rs
}

# M4e: the window grows by a pixel, not doubled: t shows no 2x2 grid.
plant_tile_window_not_doubled() {
  sed -i 's/^    let grow = |now: u32, room: u32| now.saturating_mul(2).min(room).max(now);$/    let grow = |now: u32, room: u32| now.saturating_add(1).min(room).max(now);/' crates/app/src/view.rs
}

# M4e: tile_max admits an image of its own size.
plant_tile_max_inclusive() {
  sed -i 's/^        image.width() < self.width \&\& image.height() < self.height$/        image.width() <= self.width \&\& image.height() <= self.height/' crates/app/src/config.rs
}

# M5a: later renders never use the pyramid: every reduction starts from the full raster.
plant_pyramid_never_used() {
  sed -i 's/^            let raster = if fresh { pyramid.base() } else { pyramid.level_for(hint) };$/            let raster = if fresh { pyramid.base() } else { pyramid.level_for(full) };/' crates/app/src/decode.rs
}

# M5a: the first frame halves before drawing (goal 1: it pays for levels it does not need).
plant_pyramid_on_first_frame() {
  sed -i 's/^                    fresh = true;$/                    fresh = info.stored.width() == 0;/' crates/app/src/decode.rs
}

# M5a: halving averages a transparent pixel's colour in.
plant_halving_ignores_alpha() {
  sed -i 's/^                byte(div(weighted(0), alpha)),$/                byte(div(sum(0), 4)),/' crates/pipeline/src/pyramid.rs
}

# M5b: any non-empty file counts as an image: Left/Right stop at text files.
plant_navigation_ignores_content() {
  sed -i 's/^    cartouche_formats::sniff_named(\&head, extension.as_deref()).is_some()$/    cartouche_formats::sniff_named(\&head, extension.as_deref()).is_some() || !head.is_empty()/' crates/app/src/folder.rs
}

# M5b: Right and Left navigate only when zoomed, not when fitted.
plant_arrows_never_navigate() {
  sed -i 's/^            Some(Action::Pan(dx, 0)) if self.picture.zoom.is_none() => {$/            Some(Action::Pan(dx, 0)) if self.picture.zoom.is_some() => {/' crates/app/src/view.rs
}

# M5b: the folder sorted backwards.
plant_folder_order_reversed() {
  sed -i 's/^        names.sort_by(|a, b| natural_cmp(a.as_bytes(), b.as_bytes()));$/        names.sort_by(|a, b| natural_cmp(b.as_bytes(), a.as_bytes()));/' crates/app/src/folder.rs
}

# M5c: the position never shows: the count is never taken as known.
plant_position_never_shown() {
  sed -i 's/^        if self.image.iter().any(Option::is_none) {$/        if self.image.iter().any(Option::is_some) {/' crates/app/src/folder.rs
}

# M5c: wrapping around never lists the folder again.
plant_no_relist_on_wrap() {
  sed -i 's/^        if wrapped \&\& self.given.len() == 1 {$/        if wrapped \&\& self.given.len() == 2 {/' crates/app/src/folder.rs
}

# A harmless rewrite that leaves another plant's pattern stale (zoom_never_nearest's).
plant_stale_plant() {
  sed -i 's|fx <= 1.0 / 3.0)|fx <= (1.0 / 3.0))|' crates/pipeline/src/render.rs
}

# M5d: the frame drawn ahead is never used: every next image is decoded afresh.
plant_prefetch_never_used() {
  sed -i 's/^        if !self.tiled$/        if self.tiled/' crates/app/src/view.rs
}

# M5d: a neighbour drawn for another window height is shown.
plant_prefetch_ignores_height() {
  sed -i 's/^        let i = self.slots.iter().position(|s| s.path == path \&\& s.window == window)?;$/        let i =\n            self.slots.iter().position(|s| s.path == path \&\& s.window.width() == window.width())?;/' crates/app/src/view/prefetch.rs
}

# M5d: the budget four times what it says.
plant_prefetch_over_budget() {
  sed -i 's/^            if self.slots.len().saturating_add(1).saturating_mul(each) > BUDGET {$/            if self.slots.len().saturating_add(1).saturating_mul(each) > BUDGET.saturating_mul(4) {/' crates/app/src/view/prefetch.rs
}

# The helpers drawing neighbours allowed four times their budget.
plant_helpers_over_budget() {
  sed -i 's/^                spent.checked_add(bytes).filter(|\&total| total <= HELPER_BUDGET)$/                spent.checked_add(bytes).filter(|\&total| total <= HELPER_BUDGET.saturating_mul(4))/' crates/app/src/view/prefetch.rs
}

# M6a: GIF disposal "previous" never undoes its frame.
plant_gif_previous_kept() {
  sed -i 's/^                    self.image = saved;$/                    drop(saved);/' crates/format-gif/src/lib.rs
}

# M6a: GIF disposal "background" paints white instead of clearing.
plant_gif_background_white() {
  sed -i 's/^                        row.fill(0);$/                        row.fill(255);/' crates/format-gif/src/lib.rs
}

# M6a: a 10 ms delay left as it is (browsers play it as 100 ms).
plant_delay_clamp_short() {
  sed -i 's/    if ms <= 10 { 100 } else { ms }/    if ms < 10 { 100 } else { ms }/' crates/format/src/animation.rs
}

# M6a: one pass too many.
plant_gif_passes_off_by_one() {
  sed -i 's/Passes::Times(u32::from(n).saturating_add(1))/Passes::Times(u32::from(n).saturating_add(2))/' crates/format-gif/src/lib.rs
}

# M6b: APNG "over" composes the canvas over the frame, not the frame over the canvas.
plant_apng_over_as_source() {
  sed -i 's/^                    paranoid_png::Blend::Over => over(\*s, \*d),$/                    paranoid_png::Blend::Over => over(*d, *s),/' crates/format-png/src/lib.rs
}

# PNG: a damaged image shown part black, and nothing saying so.
plant_png_partial_unmarked() {
  sed -i 's/if image.complete { Ok(raster) }/if image.complete || count > 0 { Ok(raster) }/' crates/format-png/src/lib.rs
}

# The title does not say that an image is shown in part.
plant_damage_not_said() {
  sed -i 's/^        Extent::Damaged => Some(DAMAGED),$/        Extent::Damaged => Some(DAMAGED).filter(|part| part.is_empty()),/' crates/app/src/decode.rs
}

# PNG: our limit on work never reaches paranoid-png.
plant_png_work_uncharged() {
  sed -i 's/^        max_work: limits.max_work,$/        max_work: limits.max_work.max(1 << 34),/' crates/format-png/src/lib.rs
}

# M6b: animated WebP treated as a still.
plant_webp_never_animated() {
  sed -i 's/^            Some(a) if a.frames > 1 => {$/            Some(a) if a.frames > 99 => {/' crates/format-webp/src/lib.rs
}

# A WebP cut short is shown, and nothing says so.
plant_webp_partial_unmarked() {
  sed -i 's/^        if image.complete { Ok(raster) } else { raster.cut_short() }$/        if raster.size.pixels() > 0 { Ok(raster) } else { raster.cut_short() }/' crates/format-webp/src/lib.rs
}

# A WebP frame that asks to be cleared stays under the next.
plant_webp_frame_not_cleared() {
  sed -i 's/^            self.rows(rect).for_each(|row| row.fill(\[0; 4\]));$/            self.rows(rect).for_each(|row| row.fill([1; 4]));/' crates/format-webp/src/lib.rs
}

# M6b: APNG "over" alpha scaled wrongly.
plant_apng_over_alpha() {
  sed -i 's|let a = u8::try_from(alpha.saturating_add(127) / 255).unwrap_or(u8::MAX);|let a = u8::try_from(alpha.saturating_add(127) / 256).unwrap_or(u8::MAX);|' crates/format-png/src/lib.rs
}

# M6c: the next frame is never drawn ahead: the animation shows its first frame only.
plant_animation_never_plays() {
  sed -i 's/^            .filter(|p| p.next_due().is_some())$/            .filter(|p| p.next_due().is_none())/' crates/app/src/view.rs
}

# M6c: the next deadline is the last one, without the delay: frames race.
plant_deadline_without_delay() {
  sed -i 's/self.due.checked_add(self.delay).unwrap_or(self.due)/self.due.checked_add(Duration::ZERO).unwrap_or(self.due)/' crates/app/src/view/playback.rs
}

# M6c: Space never pauses.
plant_pause_ignored() {
  sed -i 's/^        self.paused = !self.paused;$/        self.paused = self.paused \&\& now < self.due;/' crates/app/src/view/playback.rs
}

# M6c: an animation with a pass count never stops.
plant_passes_never_end() {
  sed -i 's/^            if self.passes != 0 \&\& self.done >= self.passes {$/            if self.passes != 0 \&\& self.done > self.passes.saturating_add(9) {/' crates/app/src/view/playback.rs
}

# M6: frames presented up to 200 ms before their deadline (the loop wakes early and does not
# wait out the rest): only the flicker gate's timing check can see it.
plant_frames_early() {
  sed -i 's/^            let frame_wait = due.map(|d| d.saturating_duration_since(now));$/            let frame_wait = due.map(|d| d.saturating_duration_since(now) \/ 4);/' crates/app/src/view.rs
  sed -i 's/^                if due.is_some_and(|d| now >= d) {$/                if due.is_some_and(|d| now + std::time::Duration::from_millis(200) >= d) {/' crates/app/src/view.rs
}

# M6: the frame cache is filled but never played from: every pass renders again.
plant_kept_never_played() {
  sed -i 's/^            \&\& self.picture.kept.len() == usize::try_from(count).unwrap_or(usize::MAX)$/            \&\& self.picture.kept.len() == usize::MAX/' crates/app/src/view.rs
}

# M6: the frame cache's budget doubled.
plant_keep_budget_doubled() {
  sed -i 's/^    frames.saturating_mul(each) <= KEEP_BUDGET$/    frames.saturating_mul(each) <= KEEP_BUDGET.saturating_mul(2)/' crates/app/src/view.rs
}

# M7: the desktop file drops the first type the binary opens.
plant_desktop_mime_missing() {
  # shellcheck disable=SC2016 # $types is install.sh's text, matched literally
  sed -i 's/s|@MIME_TYPES@|$types;|/s|@MIME_TYPES@|${types#*;};|/' install.sh
}

# The viewer we build is without HEIC, though it is to have it.
plant_release_without_heic() {
  sed -i 's/ -p cartouche --all-features / -p cartouche /' tools/build-release
}

# HEIC is built in though nobody asked for it.
plant_heic_on_by_default() {
  sed -i 's/^heic = \["cartouche-formats\/heic"\]$/default = ["heic"]\n&/' crates/app/Cargo.toml
}

# A phone's photo of 200 MP takes more work than it may.
plant_heic_work_as_any_other() {
  sed -i 's/max_work: limits.max_work.saturating_mul(2),/max_work: limits.max_work,/' crates/format-heic/src/lib.rs
}

# A HEIC of which something is not known here is said to be whole.
plant_heic_left_out_unsaid() {
  sed -i 's/image.missing.is_nothing()/!image.missing.damaged/' crates/format-heic/src/lib.rs
}

# The installer waits in silence, not naming the file it is on.
plant_install_download_unnamed() {
  # shellcheck disable=SC2016 # $f is install.sh's text, matched literally
  sed -i '/^      say "downloading \$f /d' install.sh
}
# The installer waits for ever on a connection that stands still.
plant_install_download_unbounded() {
  sed -i 's/ --speed-limit 1000 --speed-time 15//' install.sh
}
# M7: the installer leaves Exec naming a bare program, not the installed binary.
plant_install_exec_bare() {
  # shellcheck disable=SC2016 # $bindir is install.sh's text, matched literally
  sed -i 's/s|@BIN@|$bindir\/cartouche|g;/s|@BIN@|cartouche|g;/' install.sh
}

# M7: with no file, print and exit instead of opening the window on the logo.
plant_nothing_exits() {
  sed -i 's/^        Ok(args::Command::Nothing) => run(decode::Source::Nothing, Vec::new()),$/        Ok(args::Command::Nothing) => output::err("nothing to show").map(|()| ExitCode::from(2)),/' crates/app/src/main.rs
}

# M7: the window is created without its icon.
plant_window_icon_missing() {
  sed -i 's/^        if !icon.is_empty() {$/        if icon.is_empty() {/' crates/display/src/x11.rs
}

# M8a: a copy ignores the view: a turned image is copied upright.
plant_copy_ignores_view() {
  sed -i 's/    let shown = cartouche_pipeline::orient(\&full, info.orientation.then(view))/    let shown = cartouche_pipeline::orient(\&full, info.orientation.then(view.then(view.inverse())))/' crates/app/src/decode.rs
}

# M8a: an INCR transfer skips a byte between pieces: a large paste arrives corrupt.
plant_incr_skips_a_byte() {
  sed -i 's/^                t.sent = end;$/                t.sent = end.saturating_add(1);/' crates/display/src/x11.rs
}

# M8a: closing never hands the copy to the clipboard manager.
plant_handoff_skipped() {
  sed -i 's/^        if self.clip.is_none() || !display.hand_over_clipboard(shown)? {$/        if self.clip.is_some() || !display.hand_over_clipboard(shown)? {/' crates/app/src/view.rs
}

# M8b: Ctrl+V never finds a format it takes among those offered.
plant_paste_finds_nothing() {
  sed -i 's/match crate::paste::formats().into_iter().find(|f| offered.iter().any(|o| o == f)) {/match crate::paste::formats().into_iter().find(|f| offered.iter().all(|o| o == f)) {/' crates/app/src/view.rs
}

# M8b: --from-clipboard always says there is no image.
plant_from_clipboard_refuses() {
  sed -i 's/^        Some(h) => (decode::Source::File(h.path()), false),$/        Some(h) => (decode::Source::Refused(h.path().display().to_string()), true),/' crates/app/src/main.rs
}

# M8b: an INCR paste drops each piece's first byte.
plant_incr_paste_drops() {
  sed -i 's/^            data.extend_from_slice(\&part.value);$/            data.extend_from_slice(part.value.get(1..).unwrap_or_default());/' crates/display/src/x11.rs
}

# M8c: the window never accepts a drop.
plant_drop_never_accepted() {
  sed -i 's/^            let accept = self.drag.is_some_and(|(s, ok)| s == source \&\& ok);$/            let accept = self.drag.is_some_and(|(s, ok)| s == source \&\& !ok);/' crates/display/src/x11.rs
}

# M8c: a dropped URI's %XX escapes are kept as they are.
plant_drop_not_decoded() {
  sed -i "s/^        if b == b'%' {\$/        if b == b'%' \&\& out.len() > usize::MAX - 1 {/" crates/app/src/drop.rs
}

# M6: a step goes one frame too far, both ways (the step back lands on the same frame).
plant_step_shows_next_kept() {
  sed -i 's/^        let index = count.map_or(n, |c| n.checked_rem(c).unwrap_or(0));$/        let index = count.map_or(n, |c| n.saturating_add(1).checked_rem(c).unwrap_or(0));/' crates/app/src/view.rs
}

# M7: tiling ignores a size the window manager owns (maximized): it asks for one it refuses.
plant_tile_ignores_maximized() {
  sed -i 's/^    if managed {$/    if managed \&\& window.width() == 0 {/' crates/app/src/view.rs
}

# Opening off the main thread: a result for this window size taken as stale, so it is opened
# again forever and never shown.
plant_opening_never_shown() {
  sed -i 's/^        if request.window != window {$/        if request.window == window {/' crates/app/src/view.rs
}

# A copy of an animation is always its first frame, whatever shows.
plant_copy_first_frame_only() {
  sed -i 's/^        (Some(n), Some(anim)) => anim.frame(n).map_err(|e| e.to_string())?.3.raster.clone(),$/        (Some(_n), Some(anim)) => anim.frame(0).map_err(|e| e.to_string())?.3.raster.clone(),/' crates/app/src/decode.rs
}

# CMYK: black ink ignored.
plant_black_ink_ignored() {
  sed -i 's/^            let v = u32::from(!ink).saturating_mul(u32::from(!black)) \/ 255;$/            let v = u32::from(!ink).max(u32::from(black) \/ 256);/' crates/format/src/image.rs
}

# Inks are shown without a word of their colours being approximate.
plant_inks_unsaid() {
  sed -i 's/^        self.approximate = true;$/        self.approximate = false;/' crates/format/src/image.rs
}

# The inks of a CMYK JPEG are taken as they are stored: a negative.
plant_jpeg_inks_not_inverted() {
  sed -i '/^            Transform::Auto,$/,/^            true,$/s/^            true,$/            false,/' crates/format-jpeg/src/lib.rs
}

# Opening off the main thread: the worker starts the image's helper itself, which the kernel
# kills when the worker ends (its parent-death signal follows the thread): the next redraw fails.
plant_opening_helper_on_worker() {
  # shellcheck disable=SC1003 # each trailing backslash continues sed's appended text
  sed -i -e '/^pub(super) fn open(request: Request, mut decoder: Decoder) -> Option<Opened> {$/a\    if !matches!(decoder, Decoder::Failed) {\' \
    -e '        decoder = Decoder::spawn(crate::decode::Source::File(request.path.clone()));\' \
    -e '    }' crates/app/src/view/opening.rs
}

# A paste leaves tiling on (owner, 2026-12-16: it must take the window out of it).
plant_paste_keeps_tiling() {
  sed -i '/^        \/\/ A paste takes the window out of tiling, at its size (owner, 2026-12-16).$/{n;d}' crates/app/src/view.rs
}

# The window asks for its position again, which overrides the window manager's placement.
plant_window_places_itself() {
  sed -i 's/^            \*flags = 2;$/            *flags = 1 | 2;/' crates/display/src/x11.rs
}

# --- fuzzing ------------------------------------------------------------------------------
plant_broken_fuzz_target() {
  printf '\nfn planted() -> u8 {\n    "x"\n}\n' >> fuzz/fuzz_targets/decode.rs
}
plant_empty_fuzz_corpus() {
  rm -f fuzz/corpus/decode/*
  touch fuzz/corpus/decode/.keep
}

# --- tests and release behaviour -----------------------------------------------------------
plant_failing_test() {
  printf '\n#[test]\nfn planted() {\n    assert_eq!(1, 2);\n}\n' >> crates/format/tests/orientation_props.rs
}
plant_deleted_test() {
  perl -0777 -i -pe 's/    #\[test\]\n    fn pixels_of_the_largest_size_fit\(\) \{.*?\n    \}\n//s' crates/format/src/size.rs
  cargo fmt --all
}
plant_overflow_checks_off() {
  sed -i 's/^overflow-checks = true$/overflow-checks = false/' Cargo.toml
}
plant_panic_abort() {
  sed -i 's/^panic = "unwind"$/panic = "abort"/' Cargo.toml
}

# --- the flicker gate (docs/plan.md §6): source patches, never runtime flags ------------------
plant_flicker_background_pixel() {
  sed -i 's/^            .background_pixmap(x11rb::NONE)$/            .background_pixmap(x11rb::NONE)\n            .background_pixel(0x00ff_ffff)/' \
    crates/display/src/x11.rs
}
# The compositor path maps without hiding the window first.
plant_flicker_no_opacity() {
  perl -0777 -i -pe 's/        if self\.compositor \{\n            self\.conn\.change_property32\(.*?\)\?;\n            self\.conn\.map_window\(window\)\?;/        if self.compositor {\n            self.conn.map_window(window)?;/s' \
    crates/display/src/x11.rs
}
# The no-compositor path maps before the frame is the background.
plant_flicker_map_before_frame() {
  perl -0777 -i -pe 's/(            self\.conn\.map_window\(window\)\?;\n        \})/$1 else {\n            self.conn.map_window(window)?;\n        }/s' \
    crates/display/src/x11.rs
}
plant_flicker_configure_after_map() {
  perl -0777 -i -pe 's/(        self\.conn\.flush\(\)\?;\n        shown\.presented = Some\(frame\);)/        self.conn.configure_window(shown.window, \&ConfigureWindowAux::new().x(0))?;\n$1/s' \
    crates/display/src/x11.rs
}
# No unit test covers the app's margin colour; only the pixel probe's floor scenario can see it.
# M2 flicker review: the frame's background set, then the opacity removed with no ClearArea.
plant_flicker_no_clear() {
  sed -i '/            self.conn.clear_area(false, shown.window, 0, 0, 0, 0)?;/d' crates/display/src/x11.rs
}

# The final title set after the frame is shown, as before the M2 flicker review.
plant_flicker_title_after_present() {
  perl -0777 -pi -e 's/(    if let Some\(final_caption\) = final_title.*?\n    \}\n)(    display\.present_first\(&mut shown, frame, config\.background\)\?;\n)/$2$1/s' \
    crates/app/src/view.rs
}

# The file's orientation dropped at the final write.
plant_orientation_ignored() {
  sed -i 's/^            let orientation = info.orientation.then(params.view);$/            let orientation = params.view;/' crates/app/src/decode.rs
}

# The planner sizes the window as if it had no decorations: the independent size check (work
# area and frame extents read from the server) must catch it.
plant_planner_ignores_decorations() {
  sed -i '/pub fn client_area(/,/^    }$/ s/        let e = pending.extents;/        let e = Extents { left: 0, right: 0, ..pending.extents };/' \
    crates/display/src/x11.rs
}

# The right-hand margin left unfilled (the margin-only fill, M2 performance review).
plant_right_margin_unfilled() {
  sed -i 's/^            row.get_mut(right..).unwrap_or_default().fill(back);$/            row.get_mut(right.max(row.len())..).unwrap_or_default().fill(back);/' \
    crates/pipeline/src/render.rs
}

# The sRGB skip disabled: an identity conversion runs over the whole frame again.
plant_srgb_never_skipped() {
  sed -i 's/^    if probed == probe {$/    if probed.is_empty() {/' crates/pipeline/src/render.rs
}

plant_flicker_wrong_background() {
  sed -i 's/        margin: config.background,/        margin: [0, 0, 1],/' crates/app/src/view.rs
}
# The app ignores the configured transparency: only the alpha scenario sees it.
plant_transparency_ignored() {
  sed -i 's/        Transparency::Checker => (Underlay::Checker, None),/        Transparency::Checker => (Underlay::Colour([0, 0, 0]), None),/' \
    crates/app/src/decode.rs
}
# The oracle stops judging the map: the probe's own tests must notice.
plant_probe_rule_disabled() {
  sed -i 's/^                if compositor \&\& !hidden {$/                if compositor \&\& hidden {/' probe/src/oracle.rs
}

# name | the gate step it must fail at | an extended regex its log must match, so a plant that
# fails for another reason (no network, an unrelated advisory) is not counted as proof

# A decoder left out of the panic inventory's crate list: its panics would go unreviewed.
plant_panic_crate_forgotten() { sed -i '/^cartouche-format-qoi$/d' tools/panic-crates.txt; }

# Source code named as an image, with a NUL in it: a check that trusts the name, or takes a NUL for
# binary, passes over the character that reverses the text after it.
plant_source_named_as_image() { printf 'fn planted() {} // \342\200\256\0\n' > assets/planted.png; }

# A test binary said to need no test.
plant_floor_of_zero() { sed -i 's/^cartouche-format-qoi [0-9]*$/cartouche-format-qoi 0/' tools/test-floor.txt; }

# A new file of tests, none of which runs.
plant_test_file_asleep() {
  mkdir -p crates/format/tests
  printf '//! Planted.\n#[test]\n#[ignore = "planted"]\nfn asleep() {}\n' > crates/format/tests/asleep.rs
}

# The shared tools moved to a commit nobody here has reviewed.
plant_tool_moved_unreviewed() {
  sed -i 's/^ARG STANDARD_TOOLS=.*/ARG STANDARD_TOOLS=58aea6bfae79b937116867d6676911a94d2b89c8/' Dockerfile
}

# A floor nobody raised when tests were added: those above it could vanish unseen.
plant_floor_left_behind() { sed -i 's/^cartouche-format-qoi [0-9]*$/cartouche-format-qoi 2/' tools/test-floor.txt; }

# An allocation that aborts when it fails, in a function whose list already has one: by function and
# entry point alone, the inventory would not change.
plant_allocation_beside_reviewed() {
  sed -i 's/^        let size = Size::new(width, height).ok_or(FormatError::Corrupt("a zero-sized image"))?;$/&\n        let mut samples = samples;\n        samples.reserve_exact(count);/' \
    crates/format/src/image.rs
}

# A pipe whose reader stops at the first line: it kills the writer now and then, and the script with it.
plant_pipe_stops_early() {
  # shellcheck disable=SC2016 # the planted text, not ours to expand
  sed -i 's/^shopt -s inherit_errexit$/&\nfirst=$(ls | head -1)\n: "$first"/' tools/wait-for
}

# A QOI cut short is shown as if all of it were there.
plant_qoi_partial_unmarked() {
  sed -i 's/if image.complete { Ok(raster) }/if image.complete || count > 0 { Ok(raster) }/' crates/format-qoi/src/lib.rs
}

# Grey with alpha, from any decoder, loses its alpha.
plant_grey_alpha_opaque() {
  sed -i 's/flat_map(|&\[l, a\]| \[l, l, l, a\])/flat_map(|\&[l, a]| [l, l, l, a | 255])/' crates/format/src/image.rs
}

# OS/2's short headers are not recognised as a BMP's.
plant_bmp_os2_header_unknown() {
  sed -i 's/Some(12 | 16..=64 | 108 | 124)/Some(12 | 40..=64 | 108 | 124)/' crates/format-bmp/src/lib.rs
}

# A raw file's picture is not said to be the camera's preview.
plant_raw_preview_unsaid() {
  sed -i 's/limits).map(Raster::preview)$/limits)/' crates/format-raw/src/lib.rs
}

# A raw file turned as its preview says, which mostly says nothing, not as the file does.
plant_raw_turn_ignored() {
  sed -i 's/u16::from(found.orientation)/u16::from(found.orientation.min(1))/' crates/format-raw/src/lib.rs
  cargo fmt --all
}

# TIFF is asked before raw: files that are both are refused by it.
plant_raw_after_tiff() {
  perl -0777 -i -pe 's/(    &cartouche_format_raw::Raw,\n)(    &cartouche_format_tiff::Tiff,\n)/$2$1/' crates/formats/src/lib.rs
}

# A Photoshop file's profile of inks is taken for one of the pixels we get.
plant_psd_ink_profile_kept() {
  sed -i 's/^    icc.filter(|_profile| kept)$/    icc.filter(|_profile| kept || depth == 8)/' crates/format-psd/src/lib.rs
}

# Photoshop's thumbnail is shown as if it were the picture.
plant_psd_thumbnail_unsaid() {
  sed -i 's/return Jpeg.decode(small, info, hint, limits).map(Raster::preview);/return Jpeg.decode(small, info, hint, limits);/' crates/format-psd/src/lib.rs
}

# A GIMP file with an effect we do not draw is shown as if it were whole.
plant_xcf_effect_unsaid() {
  sed -i 's/image.missing.is_nothing()/!image.missing.damaged/' crates/format-xcf/src/lib.rs
}

# A damaged GIMP file is said to be sound, with something left out.
plant_xcf_damage_as_left_out() {
  sed -i 's/raster.cut_short()/Ok(raster.left_out())/' crates/format-xcf/src/lib.rs
}

# An AVIF of which something is not known here is said to be whole.
plant_avif_left_out_unsaid() {
  sed -i 's/image.missing.is_nothing()/!image.missing.damaged/' crates/format-avif/src/lib.rs
}

# A layered AVIF whose last layer is damaged is refused, for the one before it is smaller.
plant_avif_smaller_layer_refused() {
  sed -i 's/raster.extent != Extent::Whole$/raster.extent == Extent::Whole/' crates/format-avif/src/lib.rs
}

# One frame of an animated AVIF may take the work that is meant for all of them.
plant_avif_frame_without_a_limit() {
  sed -i 's/\.each_within(each)/.each_within(u64::MAX)/' crates/format-avif/src/lib.rs
}

# The whole of an animated AVIF gets the work that is meant for each of its frames.
plant_avif_work_for_the_film() {
  sed -i 's/theirs.max_work.saturating_mul(count.into())/theirs.max_work/' crates/format-avif/src/lib.rs
}

# An animated AVIF that stopped at a damaged frame goes on after it when asked again.
plant_avif_goes_on_after_damage() {
  sed -i 's/self.stopped = own.as_ref().err().cloned();/self.stopped = None;/' crates/format-avif/src/lib.rs
}

# An animated AVIF whose first frame is stored smaller than the rest is shown as small as that.
plant_avif_film_as_small_as_its_first_frame() {
  sed -i 's/let stored = shown(&info)?;/let stored = picture(\&info)?;/' crates/format-avif/src/lib.rs
}

# An animated AVIF is read on one thread.
plant_avif_film_on_one_thread() {
  sed -i 's/^            \.on_threads(threads());/            .on_threads(std::num::NonZeroUsize::MIN);/' crates/format-avif/src/lib.rs
}

# A frame of an animated AVIF is drawn in place of the others though its shape is another.
plant_avif_frame_of_any_shape() {
  sed -i 's/if !same_shape(raster.size, self.canvas)/if !same_shape(raster.size, raster.size)/' crates/format-avif/src/lib.rs
}

# A file whose animation cannot begin is an error, though it has a still.
plant_broken_film_is_no_still() {
  sed -i 's/own.at_the_start() \&\& !matches/!own.at_the_start() \&\& !matches/' crates/app/src/decode.rs
}

# Only the last frame of an animation is held: each step back reads the film from its start.
plant_step_back_reads_all_again() {
  sed -i 's/^        while self.bytes > self.most /        while self.bytes > self.most.min(1) /' crates/app/src/animated.rs
}

# Every frame of an animation is held, however many there are.
plant_frames_held_without_end() {
  sed -i 's/^        self.bytes = self.bytes.saturating_add(bytes_of(&frame));$/        self.bytes = self.bytes.saturating_add(0);/' crates/app/src/animated.rs
}

# HEIC pictures laid over each other are budgeted as one alone.
plant_heic_layers_not_budgeted() {
  sed -i 's/^        22$/        18/' crates/format-heic/src/lib.rs
}

# One frame of an animated HEIC may take the work that is meant for all of them.
plant_heic_frame_without_a_limit() {
  sed -i 's/\.each_within(each)/.each_within(u64::MAX)/' crates/format-heic/src/lib.rs
}

# The whole of an animated HEIC gets the work that is meant for each of its frames.
plant_heic_work_for_the_film() {
  sed -i 's/theirs.max_work.saturating_mul(count.into())/theirs.max_work/' crates/format-heic/src/lib.rs
}

# An animated HEIC that stopped at a damaged frame goes on after it when asked again.
plant_heic_goes_on_after_damage() {
  sed -i 's/self.stopped = own.as_ref().err().cloned();/self.stopped = None;/' crates/format-heic/src/lib.rs
}

# An animated HEIC whose frames are stored smaller than it is to be shown is shown as small as that.
plant_heic_film_as_small_as_its_frames() {
  sed -i 's/let stored = shown(&info)?;/let stored = picture(\&info)?;/' crates/format-heic/src/lib.rs
}

# An animated HEIC is read on one thread.
plant_heic_film_on_one_thread() {
  sed -i 's/^            \.on_threads(threads());/            .on_threads(std::num::NonZeroUsize::MIN);/' crates/format-heic/src/lib.rs
}

# A frame of an animated HEIC is drawn in place of the others though its shape is another.
plant_heic_frame_of_any_shape() {
  sed -i 's/if !same_shape(raster.size, self.canvas)/if !same_shape(raster.size, raster.size)/' crates/format-heic/src/lib.rs
}

# The version of a file's first brand is taken for a brand, and what is no AVIF for one.
plant_avif_version_as_brand() {
  sed -i 's/\[own, _version, others @ ..\]/[own, others @ .., _version]/' crates/format/src/image.rs
}

# One frame of an animated JPEG XL may take the work that is meant for all of them.
plant_jxl_frame_without_a_limit() {
  sed -i 's/\.each_within(each)/.each_within(u64::MAX)/' crates/format-jxl/src/lib.rs
}

# The whole of an animated JPEG XL gets the work that is meant for each of its frames.
plant_jxl_work_for_the_film() {
  sed -i 's/theirs.max_work.saturating_mul(count.into())/theirs.max_work/' crates/format-jxl/src/lib.rs
}

# An animated JPEG XL that stopped at a damaged frame goes on after it when asked again.
plant_jxl_goes_on_after_damage() {
  sed -i 's/self.stopped = own.as_ref().err().cloned();/self.stopped = None;/' crates/format-jxl/src/lib.rs
}

# A JPEG XL is always decoded whole, however small it is wanted.
plant_jxl_never_smaller() {
  sed -i 's/(least != (width, height)).then_some(least)/(least == (0, 0)).then_some(least)/' crates/format-jxl/src/lib.rs
}

# A neighbour is charged what other formats take, whatever its own does.
plant_neighbour_charged_as_any_format() {
  sed -i 's/helper_bytes(shown, pixel_bytes)/helper_bytes(shown, pixel_bytes.min(9))/' crates/app/src/view/prefetch.rs
}

