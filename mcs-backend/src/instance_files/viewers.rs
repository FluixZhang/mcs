//! Extension associations are hints, never proof of format or permission.
use super::{image, nbt, TEXT_LIMIT};
use serde_json::{json, Value};
pub(super) fn default_viewer(path: &str) -> &'static str {
    let name=path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    let ext=name.rsplit('.').next().unwrap_or("");
    if matches!(ext,"png"|"jpg"|"jpeg"|"gif"|"webp") { return "image"; }
    if matches!(ext,"dat"|"dat_old"|"nbt"|"mca"|"mcr"|"mcc") { return "nbt"; }
    if matches!(ext,"txt"|"log"|"md"|"markdown"|"json"|"json5"|"jsonl"|"ndjson"|"toml"|"yaml"|"yml"
        |"ini"|"cfg"|"conf"|"properties"|"xml"|"svg"|"html"|"htm"|"css"|"scss"|"csv"|"tsv"
        |"sh"|"bat"|"cmd"|"ps1"|"py"|"js"|"ts"|"tsx"|"jsx"|"lua"|"java"|"rs"|"c"|"h"|"cpp"|"hpp"
        |"gradle"|"kts"|"sql"|"mcmeta"|"lang"|"mcfunction"|"accesswidener"|"env"|"gitignore"|"gitattributes"|"editorconfig")
        || matches!(name.as_str(),"readme"|"license"|"licence"|"notice"|"changelog"|"dockerfile"|"makefile") { return "text"; }
    "info"
}
pub(super) fn options(path: &str,size: u64,directory: bool) -> Value {
    if directory { return json!([]); }
    let text=size<=TEXT_LIMIT;
    let image=path!="server.properties"&&size<=image::IMAGE_LIMIT;
    let nbt=nbt::is_region(path)||size<=nbt::INPUT_LIMIT;
    json!([
        {"id":"text","available":text,"reason":if text{""}else{"文本预览上限 1 MiB；请下载后使用专用工具"}},
        {"id":"image","available":image,"reason":if image{""}else{"图片超过 8 MiB 或该路径仅支持文本查看"}},
        {"id":"nbt","available":nbt,"reason":if nbt{""}else{"单份 NBT 输入上限 16 MiB；区域文件仅支持 mca/mcr"}}
    ])
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn associations_and_size_preflight() {
        for (path,mode) in [("README","text"),("a.SVG","text"),("a.html","text"),(".env","text"),
            ("a.png","image"),("a.WEBP","image"),("level.dat_old","nbt"),("r.0.0.mca","nbt"),
            ("a.jar","info"),("unknown","info"),("a.ico","info")] { assert_eq!(default_viewer(path),mode); }
        let large=options("a.bin",nbt::INPUT_LIMIT+1,false);
        assert!(large.as_array().unwrap().iter().all(|v|v["available"]==false));
        assert_eq!(options("r.0.0.mca",u64::MAX,false)[2]["available"],true);
        assert_eq!(options("server.properties",12,false)[1]["available"],false);
        assert_eq!(options("world",0,true),json!([]));
    }
}
