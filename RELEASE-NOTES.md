# Release notes

## 0.1.0

The first release of the native Linux port. The tarball needs glibc 2.44 or newer, so it runs
on rolling distributions only (Arch, CachyOS, openSUSE Tumbleweed and the like). On other
distributions, build from source. You need your own copy of the game files.

### What works

- The larp renderer runs the title on an NVIDIA RTX 5090 and an AMD RX 9070 XT at about
  60 fps. Load the built-in profile for your card, "larp NVIDIA" or "larp AMD".
- larp's performance panel shows frame rate, frame times, lows, GPU load and memory. The
  profiles turn it on, and F9 hides it.
- F10 opens larp's settings menu. The launcher's "Cheats" setting adds a page of
  single-player cheats there. It is off by default.
- On NVIDIA, the driver's Smooth Motion frame generation works and the NVIDIA profile turns
  it on.

### Known issues

- The first start takes 400 to 700 seconds while the pipelines are built, and the title takes
  no input until they are. Later starts are shorter. The launcher's Prepare translates the
  shaders ahead of time.
- One run on the AMD card crashed after about 8 minutes. We are looking into it.
- Some hitches remain when the title meets a pipeline for the first time.
- Keeping every pipeline in memory costs about 11 GB of RAM.
- DLSS, FSR and the Windows frame generation paths of larp are not available on Linux.
- Only the two cards above have been tried.

### The direct Vulkan engine

The experimental direct Vulkan engine is in the source tree (`./build.sh --vulkan`) and in
the tarball. With the title it creates every pipeline, but it does not draw a scene yet.
Mesh shaders are the main missing feature. larp stays the renderer to play with.
