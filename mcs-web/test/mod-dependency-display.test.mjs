import test from 'node:test';
import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
import React from 'react';
import {renderToStaticMarkup} from 'react-dom/server';
import {createServer} from 'vite';

test('installed dependency rows keep Modrinth names and links but never other sources', async t => {
  const server = await createServer({configFile:false, root:fileURLToPath(new URL('../',import.meta.url)),
    server:{middlewareMode:true,hmr:false,watch:null}, appType:'custom'});
  t.after(() => server.close());
  const {ModDependenciesView} = await server.ssrLoadModule('/src/components/workspace/ModDependenciesView.tsx');
  const show = mod => renderToStaticMarkup(React.createElement(ModDependenciesView,{mod}));
  const local = {source:'file', dependency_id:'descriptor_only',status:'client_unverified',status_label:'客户端文件未核验'};
  const platform = {source:'modrinth',dependency_id:'modrinth:Config',status:'satisfied',status_label:'已匹配平台文件',
    dependency_name:'Example Config',dependency_url:'https://modrinth.com/mod/Config'};
  const other = {source:'curseforge',dependency_id:'curseforge:123',kind:'embedded',status:'no_problem',status_label:'非必需平台关系'};
  const html = show({file:'example.jar',dependency_relations:{available:true,verification_scope:'client_files',outgoing:[
    {...local,kind:'required'}, {...local,kind:'required',status:'mixed',evidence:[local,platform]},other],incoming:[local]}});
  for (const expected of ['依赖项 (1 条关系)','反向关系 (0 条关系)','Example Config','https://modrinth.com/mod/Config',
    '>Modrinth</span>','已匹配平台文件']) assert.ok(html.includes(expected),expected);
  assert.doesNotMatch(html,/CurseForge|descriptor_only|客户端文件|重新检查模组|状态分歧|本地声明/);
  const project = {...platform, kind:'required', status:'project_match',status_label:'已安装；未指定版本'};
  const pinned = {...platform,kind:'required',dependency_id:'modrinth:Config@6IzdThGc',status:'release_id_mismatch',
    status_label:'本地版本与指定版本的发布 ID 不同',target_version:'1.0.6',target_release_id:'mRS9jw1s'};
  const rows = [{...pinned,source_file:'example.jar',target_file:'installed.jar',evidence:[pinned,project]}];
  const grouped = show({file:'example.jar',dependency_relations:{available:true,outgoing:rows,incoming:[]}});
  for (const expected of ['各项声明见来源证据','来源证据（2 条）','本地文件对应的是另一个发布版本']) assert.ok(grouped.includes(expected),expected);
  assert.doesNotMatch(grouped,/已安装模组的依赖与冲突仅核对|未匹配到声明的冲突对象不算问题|状态分歧|版本冲突|发布 ID|6IzdThGc|mRS9jw1s|modrinth:Config/);
  for (const [status, status_label] of [['project_match','已安装；未指定版本'], ['exact_match','已安装指定版本'], ['version_mismatch','本地文件不是指定版本的文件']]) {
    const relation = {...(status === 'project_match' ? project : pinned), status, status_label};
    const html = show({file:'example.jar',dependency_relations:{available:true,outgoing:[relation],incoming:[]}});
    assert.ok(html.includes(`>${status_label}</span>`), status);
  }
  const repeatedSource = {...rows[0], evidence:[pinned, {...platform, status:'project_match'}, project]};
  const summary = show({file:'example.jar',dependency_relations:{available:true,outgoing:[repeatedSource],incoming:[]}});
  for (const provider of ['Modrinth']) {
    assert.equal(summary.split(`>${provider}</span>`).length - 1, 1, 'one badge per distinct source');
    assert.ok(summary.includes(`title="基于文件 SHA 哈希匹配的 ${provider} 发布声明"`));
  }
  const incompatible = show({file:'example.jar',dependency_relations:{available:true,outgoing:[{...project,kind:'incompatible',status:'conflict',status_label:'旧版状态'}],incoming:[]}});
  assert.match(incompatible,/冲突项检测 \(1 项冲突 \/ 1 条声明\)/); assert.match(incompatible,/依赖项 \(0 条关系\)/);
  assert.doesNotMatch(incompatible,/旧版状态|>声明不能一起使用</);
  const cfOnly = show({file:'cf.jar',dependency_relations:{available:true,outgoing:[other],incoming:[]}});
  assert.match(cfOnly,/未在 modrinth 找到模组信息。/); assert.doesNotMatch(cfOnly,/此版本未列出依赖/);
  const empty = show({file:'verified.jar',verified_modrinth_release:{version_number:'1'},dependency_relations:{available:true,outgoing:[],incoming:[]}});
  assert.match(empty,/此版本未列出依赖/);
  const single = show({file:'example.jar',dependency_relations:{available:true,outgoing:[{...pinned,evidence:[{...pinned,requested_version:"6IzdThGc",local_release_version:"mRS9jw1s"}]}],incoming:[]}});
  assert.match(single,/Modrinth 指定版本：未获取版本号，请同步模组信息/); assert.match(single,/本地版本：1.0.6/);
  assert.doesNotMatch(single,/6IzdThGc|mRS9jw1s|modrinth:Config|发布 ID|来源证据（/);
  const cached = show({file:'example.jar',dependency_relations:{available:true,outgoing:[{...pinned,requested_version:'1.0.3',local_release_version:'1.0.7'}],incoming:[]}});
  assert.match(cached,/Modrinth 指定版本：1.0.3</); assert.match(cached,/本地版本：1.0.7</);
  assert.doesNotMatch(cached,/1\.0\.6|6IzdThGc|mRS9jw1s/);
  const legacy = show({file:'example.jar',diagnosis:{dependencies:[{mod_id:'descriptor_only',status:'missing'}]}});
  assert.match(legacy,/暂不可用/); assert.doesNotMatch(legacy,/descriptor_only|客户端文件/);
});
