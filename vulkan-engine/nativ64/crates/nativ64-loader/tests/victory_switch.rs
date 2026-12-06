//! With the `victory` feature and `NATIV64_D3D12=victory`, `xg_xs` binds to nativ64-victory.
#![cfg(feature = "victory")]

mod xg_pe;

#[test]
fn xg_binds_to_victory_when_selected() {
    // Before anything reads the switch (it is read once per process).
    std::env::set_var("NATIV64_D3D12", "victory");
    assert!(nativ64_victory::selected());
    let img = nativ64_loader::Image::load(&xg_pe::build(), &Default::default()).unwrap();
    let want = ["XGCreateTextureComputer", "XGSuggestSwizzleMode"]
        .map(|n| nativ64_victory::lookup("xg_xs", n).unwrap().addr as u64);
    assert_eq!(xg_pe::bound(&img), want);
    assert_eq!(img.unresolved().count(), 0);
    let gpu = nativ64_gpu::lookup("xg_xs", "XGCreateTextureComputer")
        .unwrap()
        .addr as u64;
    assert_ne!(want[0], gpu);
}
