# Window, graphics memory and storage

`nativ64-gpu` supplies the Wayland window, keyboard events and title, the XMem page pool,
and DirectStorage queues. The window code fits the source picture into the
compositor window without changing its aspect ratio. Larp registers observers on the page pool and supplies the
BCPack decoder for compressed reads. The loader binds `xmem` and `xcrdapi` here.

D3D12 and XG imports go to `nativ64-larp`. It uses `larp-gpu` for drawing,
`larp-shader` for translation and `larp-formats` for texture layouts.
The old Vulkan replay, shader translator and detiler are in commit `dd4436c`.
