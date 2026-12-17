fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // Icon and version info for the Windows .exe. Windows shows these texts in
    // system prompts (firewall, microphone access, file properties) – keep them English.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "EasyTalk");
        res.set("FileDescription", "EasyTalk - peer-to-peer chat, calls and screen sharing");
        res.set("CompanyName", "EasyTalk");
        res.set("LegalCopyright", "MIT License");
        res.set("OriginalFilename", "EasyTalk.exe");
        res.set("InternalName", "EasyTalk");
        res.set("Comments", "Serverless peer-to-peer messenger with end-to-end encryption");
        res.set_language(0x0409); // English (United States)
        if let Err(e) = res.compile() {
            println!("cargo:warning=Could not embed Windows resources: {e}");
        }
    }
}
