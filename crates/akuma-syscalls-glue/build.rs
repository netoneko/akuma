fn main() {
    // Every `kernel_*` cfg this crate's source reads must be forwarded, or it
    // silently compiles the other arm. Exactly the cfgs this crate's source reads.
    //
    // **Grep for both spellings**, the attribute and the `cfg!(..)` macro form:
    // `grep -rohE 'kernel_[a-z_]+'` and filter by hand. The BKL carve-outs
    // (`cfg!(kernel_bkl_smp)` in each family's `COMPILED_IN`) were their own
    // `kernel_no_bkl_*` cfgs until 2026-11-11; `smp-shared` now implies them, and
    // A/B is the runtime toggles in `akuma_bkl::policy`.
    for c in ["kernel_bkl_smp", "kernel_tests"] {
        println!("cargo::rustc-check-cfg=cfg({c})");
    }
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_BKL_SMP");
    if std::env::var("CARGO_FEATURE_BKL_SMP").is_ok() {
        println!("cargo:rustc-cfg=kernel_bkl_smp");
    }
    // `no-tests` is an opt-*out*, so its absence is what enables the suite.
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_NO_TESTS");
    if std::env::var("CARGO_FEATURE_NO_TESTS").is_err() {
        println!("cargo:rustc-cfg=kernel_tests");
    }

    // ---- build identity -------------------------------------------------
    //
    // `AKUMA_GIT_SHA` and `AKUMA_KERNEL_VERSION` (`version.rs`, `proc.rs`'s uname): `akuma-build-identity`, shared with
    // the wasm kernel so the two cannot derive them differently. `AKUMA_BUILD_PROFILE` stays here: it names this
    // crate's own feature set.
    akuma_build_identity::emit("../../Cargo.toml");

    // The `extreme-size` profile is the only one at opt-level "z"; it names the
    // codegen, not a feature set.
    let smp_shared = std::env::var("CARGO_FEATURE_BKL_SMP").is_ok();
    let size_opt = std::env::var("OPT_LEVEL").as_deref() == Ok("z");
    let build_profile = if size_opt {
        "extreme-size"
    } else if smp_shared {
        "release-smp-shared"
    } else {
        "release"
    };
    println!("cargo:rustc-env=AKUMA_BUILD_PROFILE={build_profile}");
}
