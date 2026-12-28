/// puts the icon in the Windows .exe, so that Explorer and shortcuts show it.
///
/// the window and taskbar icon is set in main.rs, and works on every system.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/bpm-analyser.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // this needs the resource compiler from the Windows SDK. without it the app still works, so
    // don't stop the build
    if let Err(error) = winresource::WindowsResource::new()
        .set_icon("assets/bpm-analyser.ico")
        .compile()
    {
        println!("cargo:warning=the .exe has no icon: {error}");
    }
}
