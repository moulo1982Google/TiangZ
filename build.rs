fn main() {
    println!("cargo:rerun-if-env-changed=TIANGZ_ENGINE_ROOT");
    println!("cargo:rerun-if-env-changed=TIANGZ_MODULE_NATIVE_BRIDGE");
    if let Some(root) = std::env::var_os("TIANGZ_ENGINE_ROOT") {
        std::env::set_current_dir(&root).expect("cannot enter TiangZ engine source root");
        println!(
            "cargo:rerun-if-changed={}",
            std::path::Path::new(&root).join("src").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            std::path::Path::new(&root).join("third_party").display()
        );
    }
    let bridge = if let Some(file) = std::env::var_os("TIANGZ_MODULE_NATIVE_BRIDGE") {
        println!(
            "cargo:rerun-if-changed={}",
            std::path::Path::new(&file).display()
        );
        std::fs::read_to_string(file).expect("cannot read module Native bridge")
    } else {
        "pub(crate) fn workers() -> Vec<crate::native_worker::WorkerSpec> { vec![] }\npub(crate) fn binary_workers() -> Vec<crate::native_worker::BinaryWorkerSpec> { vec![] }\npub(crate) const FINGERPRINT: &str = \"\";\npub(crate) fn extensions() -> Vec<deno_core::Extension> { vec![] }\npub(crate) fn bootstraps() -> &'static [(&'static str, &'static str)] { &[] }\npub(crate) fn configure_project_root(_root: &std::path::Path) -> anyhow::Result<()> { Ok(()) }\n".to_string()
    };
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR missing"));
    std::fs::write(output.join("module_native.rs"), bridge)
        .expect("cannot write module Native bridge");
    if std::env::var_os("CARGO_PKG_NAME").as_deref()
        == Some(std::ffi::OsStr::new("tiangz-module-host"))
    {
        // 组合宿主通过单一 TiangZ(tiangz_transport) 依赖复用原生库与 TLS 登记表，跳过重复 C/C++ 编译。
        // Composite host links the single TiangZ(tiangz_transport) lib crate; skip duplicate C/C++ builds.
        return;
    }
    println!("cargo:rerun-if-changed=third_party/kcp/ikcp.c");
    println!("cargo:rerun-if-changed=third_party/kcp/ikcp.h");
    println!("cargo:rerun-if-changed=src/native/kcp_shim.c");

    println!("cargo:rerun-if-changed=third_party/recastnavigation/Recast/Include");
    println!("cargo:rerun-if-changed=third_party/recastnavigation/Recast/Source");
    println!("cargo:rerun-if-changed=third_party/recastnavigation/Detour/Include");
    println!("cargo:rerun-if-changed=third_party/recastnavigation/Detour/Source");
    println!("cargo:rerun-if-changed=third_party/recastnavigation/DetourTileCache/Include");
    println!("cargo:rerun-if-changed=third_party/recastnavigation/DetourTileCache/Source");
    println!(
        "cargo:rerun-if-changed=third_party/recastnavigation/RecastDemo/Include/ChunkyTriMesh.h"
    );
    println!(
        "cargo:rerun-if-changed=third_party/recastnavigation/RecastDemo/Source/ChunkyTriMesh.cpp"
    );
    println!("cargo:rerun-if-changed=src/native/navmesh_shim.cpp");
    println!("cargo:rerun-if-changed=src/native/navmesh_shim.h");

    if std::env::var_os("CARGO_FEATURE_KCP").is_some() {
        // 先编译第一方桥接库再编译第三方库，保证 Unix 静态链接按左到右顺序解析符号。
        // Compile the first-party shim before third-party ikcp so Unix static linkers resolve symbols left-to-right.
        cc::Build::new()
            .file("src/native/kcp_shim.c")
            .include("third_party/kcp")
            .warnings(true)
            .compile("tiangz_kcp_shim");

        cc::Build::new()
            .file("third_party/kcp/ikcp.c")
            .include("third_party/kcp")
            .warnings(false)
            .compile("ikcp");
    }

    // 第一方导航桥接开启编译器告警，并在 MSVC 上启用 /EHsc 展开语义；第三方 Recast/Detour 保持静音。
    // Enable compiler warnings (and MSVC /EHsc unwind semantics) on the first-party navmesh shim while keeping third-party Recast/Detour quiet.
    let mut navmesh_shim = cc::Build::new();
    navmesh_shim
        .cpp(true)
        .std("c++17")
        .include("third_party/recastnavigation/Recast/Include")
        .include("third_party/recastnavigation/Detour/Include")
        .include("third_party/recastnavigation/DetourTileCache/Include")
        .include("third_party/recastnavigation/RecastDemo/Include")
        .file("src/native/navmesh_shim.cpp")
        .warnings(true);
    if navmesh_shim.get_compiler().is_like_msvc() {
        navmesh_shim.flag("/EHsc");
    }
    navmesh_shim.compile("tiangz_navmesh_shim");

    let mut recast = cc::Build::new();
    recast
        .cpp(true)
        .std("c++17")
        .include("third_party/recastnavigation/Recast/Include")
        .include("third_party/recastnavigation/Detour/Include")
        .include("third_party/recastnavigation/DetourTileCache/Include")
        .include("third_party/recastnavigation/RecastDemo/Include")
        .file("third_party/recastnavigation/RecastDemo/Source/ChunkyTriMesh.cpp");
    for source in glob_sources("third_party/recastnavigation/Recast/Source") {
        recast.file(source);
    }
    for source in glob_sources("third_party/recastnavigation/Detour/Source") {
        recast.file(source);
    }
    for source in glob_sources("third_party/recastnavigation/DetourTileCache/Source") {
        recast.file(source);
    }
    recast.warnings(false).compile("tiangz_recast");
}

fn glob_sources(directory: &str) -> Vec<std::path::PathBuf> {
    let mut sources = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("failed to read {directory}: {error}"))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "cpp"))
        .collect::<Vec<_>>();
    sources.sort();
    sources
}
