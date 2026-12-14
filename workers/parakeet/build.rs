fn main() {
    // transcribe-cpp-sys 0.6's static link manifest lists the ggml backends,
    // but omits their private driver and runtime dependencies on Linux.
    if cfg!(feature = "cuda") {
        println!("cargo:rustc-link-search=native=/usr/local/cuda/targets/x86_64-linux/lib");
        for library in ["cuda", "cudart", "cublas", "cublasLt"] {
            println!("cargo:rustc-link-lib={library}");
        }
    }
    if cfg!(feature = "vulkan") {
        println!("cargo:rustc-link-lib=vulkan");
    }
}
