pub mod framebuffer;
pub mod intel;
pub mod virtio;

/// Selected output for the compositor. VirtIO takes over on first present.
pub fn output_name() -> &'static str {
    if !framebuffer::is_initialized() {
        "no framebuffer (serial only)"
    } else if virtio::is_initialized() {
        "VirtIO GPU"
    } else if intel::is_initialized() {
        "Intel HD Graphics 620"
    } else {
        "UEFI GOP framebuffer"
    }
}
