import test from 'node:test';
import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
import React from 'react';
import {renderToStaticMarkup} from 'react-dom/server';
import {createServer} from 'vite';

test('grouped unresolved projects render declared sides only from local evidence', async t => {
  const server = await createServer({configFile:false, root:fileURLToPath(new URL('../',import.meta.url)),
    server:{middlewareMode:true,hmr:false,watch:null}, appType:'custom'});
  t.after(() => server.close());
  const {ModDependenciesView} = await server.ssrLoadModule('/src/components/workspace/ModDependenciesView.tsx');
  const show = scoped => {
    const outgoing = ['required','optional'].map((kind, i) => {
      const source = 'modrinth', id = ['7tEfOcA7','BOHUKqOz'][i];
      const ev = {source, dependency_id:`modrinth:${id}`, status:'unknown',status_label:'待确认'};
      const local = { ...ev, source:'file', dependency_id:['mezz_config','mezz_config_gui'][i] };
      return {...ev,kind,source_file:'jei.jar',target_file:null,dependency_name:['MezzConfig','MezzConfig GUI'][i],
        evidence:[...(scoped || i === 0 ? [{...local,...(scoped && {declared_sides:[i===0?'both':'client']})}] : []),
          ev,{...ev,source:'curseforge',declared_sides:['server']}]}; // platform is never a descriptor-scope witness
    });
    return renderToStaticMarkup(React.createElement(ModDependenciesView,{mod:{file:'jei.jar',dependency_relations:{available:true,outgoing,incoming:[]}}}));
  };
  const old = show(false), fresh = show(true);
  for (const html of [old,fresh]) {
    assert.match(html,/MezzConfig GUI/); assert.match(html,/依赖项 \(2 条关系\)/);
    assert.doesNotMatch(html,/本地声明：仅服务端/);
  }
  assert.doesNotMatch(old,/本地声明：[双仅]/);
  assert.match(fresh,/本地声明：双端/); assert.match(fresh,/本地声明：仅客户端/);
});

test('package-provided IDs render as named rows, not links back to their enclosing mod', async t => {
  const server = await createServer({configFile:false, root:fileURLToPath(new URL('../',import.meta.url)),
    server:{middlewareMode:true,hmr:false,watch:null}, appType:'custom'});
  t.after(() => server.close());
  const {ModDependenciesView} = await server.ssrLoadModule('/src/components/workspace/ModDependenciesView.tsx');
  const file='squaremap.jar';
  const outgoing=['adventure_platform_neoforge','cloud','terraform','external'].map(id => ({source:'file',source_file:file,
    target_file:id==='external'?'external.jar':file, provided_in_source:id!=='external', dependency_id:id, target_version:id==='terraform'?'7.0.1':null,
    kind:'required',status:id==='terraform'?'bundled_provider':'satisfied',status_label:'正常'}));
  const mod={file,name:'Squaremap',enabled:true,dependency_relations:{available:true,outgoing,incoming:[]}};
  const html=renderToStaticMarkup(React.createElement(ModDependenciesView,{mod,allMods:[mod,{file:'external.jar',name:'External',enabled:true}],onSelectMod:()=>{}}));
  assert.match(html,/依赖项 \(4 条关系\)/); assert.match(html,/反向关系 \(0 条关系\)/);
  for(const id of ['adventure_platform_neoforge','cloud','terraform']) assert.ok(html.includes(`>${id}</span>`));
  assert.equal(html.split('>包内提供</span>').length-1, 3);
  assert.match(html,/包内版本：7\.0\.1/);
  assert.doesNotMatch(html,/切换查看 Squaremap/); assert.match(html,/切换查看 External/);
});

test('client file projections replace server-only raw verdicts only within client scope', async t => {
  const server = await createServer({configFile:false, root:fileURLToPath(new URL('../',import.meta.url)),
    server:{middlewareMode:true,hmr:false,watch:null}, appType:'custom'});
  t.after(() => server.close());
  const {dependencyDisplayStatus} = await server.ssrLoadModule('/src/components/workspace/ModDependenciesView.tsx');
  for (const status of ['client_unverified','satisfied','missing','version_mismatch','conflict','no_problem','client_candidates_mixed']) {
    const dep={status:'ambiguous_provider',display_status:status,verification_scope:'client_files'};
    assert.equal(dependencyDisplayStatus(dep),status);
  }
  assert.equal(dependencyDisplayStatus({status:'satisfied',display_status:'alias_only_unverified'}),'alias_only_unverified');
  assert.equal(dependencyDisplayStatus({status:'conflict',display_status:'satisfied'}),'conflict');
});

test('legacy provider detail needs an explicit per-dependency display override', async t => {
  const server = await createServer({configFile:false, root:fileURLToPath(new URL('../',import.meta.url)),
    server:{middlewareMode:true,hmr:false,watch:null}, appType:'custom'});
  t.after(() => server.close());
  const {ModDependenciesView} = await server.ssrLoadModule('/src/components/workspace/ModDependenciesView.tsx');
  const show = extra => renderToStaticMarkup(React.createElement(ModDependenciesView,{mod:{file:'consumer.jar',
    diagnosis:{dependencies:[{mod_id:'lib',status:'ambiguous_provider',status_label:'多个文件提供此模组',...extra}]}}}));
  const shared = show({display_status:'shared_provider'});
  assert.match(shared,/共享库 · 版本均兼容/);
  assert.match(shared,/不表示重复安装，也无需补装/);
  assert.doesNotMatch(shared,/依赖来源不唯一/);
  const bundled = show({display_status:'bundled_provider'});
  assert.match(bundled,/包内提供 · 当前文件内含符合声明的版本/);
  assert.doesNotMatch(bundled,/依赖来源不唯一|独立文件|独立 JAR|共享库/);
  assert.match(show({display_status:'embedded_providers'}),/仅内嵌提供/);
  assert.match(show({display_status:'root_matches_nested_mismatch'}),/版本提示：独立文件符合要求/);
  assert.match(show({status:'conflict',status_label:'不兼容',display_status:'embedded_providers'}),/不兼容/);
  assert.match(show({}),/依赖来源不唯一/);
});
