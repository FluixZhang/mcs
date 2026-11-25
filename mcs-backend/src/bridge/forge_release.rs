//! Exact Forge release coordinates shared by official seed download and probe launch.
//! Existence and Minecraft/build pairing are established by the server catalog and
//! the SHA-256-verified installer's profile, not by guessing a Forge major number.
use std::path::PathBuf;

pub(crate) struct ForgeRelease<'a> {
    mc: &'a str,
    build: &'a str,
}

impl<'a> ForgeRelease<'a> {
    pub(crate) fn exact(mc: &'a str, build: &'a str) -> Result<Self, &'static str> {
        fn number(p: &str) -> bool {
            !p.is_empty()
                && (p == "0" || !p.starts_with('0'))
                && p.bytes().all(|b| b.is_ascii_digit())
        }
        if mc.len() > 32 || !mc.split('.').all(number) {
            return Err("Expected an exact Minecraft release");
        }
        let parts: Vec<_> = mc.split('.').collect();
        if !matches!(parts.as_slice(), ["1", "20" | "21", ..] | ["26", _, ..])
            || !(2..=3).contains(&parts.len())
        {
            return Err("Forge live validation supports Minecraft 1.20.x, 1.21.x and 26.x; legacy launch layouts are unsupported");
        }
        if build.len() > 32
            || build.split('.').count() != 3
            || !build.split('.').all(number)
        {
            return Err("Expected an exact numeric Forge build (e.g. 47.4.28)");
        }
        Ok(Self { mc, build })
    }
    pub(crate) fn coordinate(&self) -> String {
        format!("{}-{}", self.mc, self.build)
    }
    pub(crate) fn profile(&self) -> String {
        format!("{}-forge-{}", self.mc, self.build)
    }
    pub(crate) fn url(&self) -> String {
        let id = self.coordinate();
        format!("https://maven.minecraftforge.net/net/minecraftforge/forge/{id}/forge-{id}-installer.jar")
    }
    pub(crate) fn argfile(&self) -> PathBuf {
        PathBuf::from("libraries/net/minecraftforge/forge")
            .join(self.coordinate())
            .join("unix_args.txt")
    }
    pub(crate) fn shim(&self) -> String {
        format!("forge-{}-shim.jar", self.coordinate())
    }
}
