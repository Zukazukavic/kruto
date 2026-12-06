//! With the `victory` feature built in but `NATIV64_D3D12` unset, `xg_xs` stays nativ64-gpu's.
#![cfg(feature = "victory")]

mod xg_pe;

#[test]
fn xg_stays_nativ64s_when_not_selected() {
    std::env::remove_var("NATIV64_D3D12");
    assert!(!nativ64_victory::selected());
    let img = nativ64_loader::Image::load(&xg_pe::build(), &Default::default()).unwrap();
    let want = ["XGCreateTextureComputer", "XGSuggestSwizzleMode"]
        .map(|n| nativ64_gpu::lookup("xg_xs", n).unwrap().addr as u64);
    assert_eq!(xg_pe::bound(&img), want);
}
