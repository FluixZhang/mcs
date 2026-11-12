# 整合包版本清单与详情

`GET /api/modpacks/{provider}/{project_id}/metadata/{version_id}`

返回所选整合包文件清单中的实际数据，而不是搜索结果的项目级兼容范围或平台的项目依赖关系：

```json
{
  "game_versions": ["1.20.1"],
  "loaders": [{ "id": "forge", "version": "47.2.20" }],
  "dependencies": [{
    "project_id": "238222",
    "name": "Just Enough Items (JEI)",
    "file_id": "1234",
    "filename": null,
    "dependency_type": "required",
    "resolved": true
  }]
}
```

- CurseForge：读取所选 ZIP 的 `manifest.json`，从 `minecraft.version`、`minecraft.modLoaders` 与 `files` 提取数据，分批解析模组名称。
- Modrinth：读取所选 `.mrpack` 的 `modrinth.index.json`，从 `dependencies` 提取 MC / Loader 构建，按文件哈希解析模组。无法解析名称的条目保留实际文件名，标记 `resolved: false`，不伪造项目 ID。
- 项目与版本归属、清单解压大小和文件数量均需检查。受限下载、损坏文件或缺失清单返回 `502 pack_metadata_unavailable`，不冒充空模组清单或猜测 Loader 版本。
- `/dependencies/{version_id}` 是同一清单数据中 `dependencies` 数组的兼容入口。
- 成功结果进程内缓存 5 分钟，最多 16 个版本；错误不缓存。

前端每次打开详情都进入“介绍与玩法”。详情采用项目简介、主内容与版本侧栏的分区布局，展示选中版本的 MC 和 Loader 类型，不展示精确 Loader 构建号。只有进入“包含模组”时才读取压缩包清单，不会为展示介绍而下载包。更新日志仅保留在版本页内。

本地导入使用 ZIP 中央目录和实际解压后的清单，不再用正则扫描压缩字节或硬编码 MC / Loader 默认值。解析失败会明确提示。

## 已安装实例图标

整合包安装时将图标保存到实例的 `.mcs/pack-icon`，收据中的 `icon_url` 使用 `/api/instances/{id}/icon`。旧实例的外部来源仅在后端保留，首次访问资源时可缓存到本地；后续读取不依赖 CDN。图标获取失败使用占位显示，不回退到外部渲染地址。

资源接口需要管理员会话，返回图片 MIME、`nosniff`、私有缓存策略和 SHA-256 ETag，支持 304；图片不存在时返回 404。只接收 PNG、JPEG、WebP、GIF，最大 512 KiB。读写拒绝符号链接、硬链接及非普通文件，写入使用同步后的原子替换。网络请求不占实例生命周期锁，惰性写入前重新核对注册与删除状态；删除实例会一并删除图标。

## 验证

```bash
cd mcs-web
npx tsc --noEmit
npm run build
cd ../mcs-backend
cargo test --lib api_modpack::metadata::tests
```

真实浏览器验收脚本：`test-scripts/stage1/verify-modpack-ui.cjs`。需要已启动并登录的 Chromium CDP（默认 `127.0.0.1:9222`），或通过环境变量 `MCS_TEST_SESSION` 提供测试会话。脚本操作 CurseForge、Modrinth、本地 ZIP 导入，验证非空模组清单、按版本显示 MC 和 Loader 类型、不为介绍请求清单、底部已选包点击、重新打开详情重置子菜单、信息确认不包含运行参数、取消或关闭后重置向导以及桌面/移动端布局。截图和 JSON 结果保存至 `/data/srv/build/mcs/test-data/ui-verification`。不会启动 Minecraft 实例。
