include!("../../packaging/windows/resource.rs");

fn main() {
    embed_resource("mdcap-app", "mdcap capture, editor and recorder");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // All direct Media Foundation imports used by the application are in mfplat.
        // CoCreateInstance loads the registered codec DLLs when the codecs are opened.
        println!("cargo::rustc-link-arg-bin=mdcap-app=/DELAYLOAD:mfplat.dll");
        // Only the updater uses WinHTTP. The standby child, which waits all day, never loads it.
        println!("cargo::rustc-link-arg-bin=mdcap-app=/DELAYLOAD:winhttp.dll");
        println!("cargo::rustc-link-arg-bin=mdcap-app=delayimp.lib");
    }
}
