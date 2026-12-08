# akuma-virtio-sound

The optional `/dev/dsp` audio integration, including the virtio-drivers sound
HAL and the HDA backend dispatch. The kernel enables it with `--features sound`;
without that feature the audio devices are absent. The `platform-firecracker`
feature disables the virtio-sound driver on that platform.

The HAL and transport retain the unsafe DMA and MMIO contracts required by
virtio-drivers. They moved here from `akuma-virtio`; this isolates those sites
for review but does not eliminate them.
