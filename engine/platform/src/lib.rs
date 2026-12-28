//! The only OS-dependent service used by T1Bridge's protocol crate.
//! See the upstream t1_secret_wipe.c. No Windows-specific storage is needed.
pub mod secret {
    /// Clear the caller's exact buffer, including in an optimized build.
    #[inline(never)]
    pub fn wipe(bytes: &mut [u8]) {
        for byte in bytes {
            // SAFETY: this is a live, exclusively borrowed byte within the slice.
            unsafe { std::ptr::write_volatile(byte, 0) }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    #[test]
    fn only_mutated_slice_is_cleared() {
        let mut bytes = [0x33; 5];
        wipe(&mut bytes[1..4]);
        assert_eq!(bytes, [0x33, 0, 0, 0, 0x33]);
        wipe(&mut []);
    }
}
