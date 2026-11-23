import test from 'node:test';
import assert from 'node:assert/strict';
import React from 'react';
import {renderToStaticMarkup} from 'react-dom/server';
import {createServer} from 'vite';
import {fileURLToPath} from 'node:url';

test('unresolved selection rows identify declared projects and version-only references', async t => {
  const server = await createServer({configFile:false, root:fileURLToPath(new URL('../', import.meta.url)),
    server:{middlewareMode:true,hmr:false,watch:null}, appType:'custom'});
  t.after(() => server.close());
  const {BatchSelectionStage} = await server.ssrLoadModule('/src/components/workspace/additions/BatchSelectionStage.tsx');
  const root = {role:'root', item_id:'internal-root', file_id:'internal-file', selected:true, locked_by:[],
    identity:{provider:'curseforge',project_id:'123',version_id:'45'}};
  const optional = {role:'optional', item_id:'internal-opt', project_id:'789', metadata_state:'unresolved', selected:false};
  const required = {role:'required', item_id:'internal-dep', declared_version_id:'67', locked_by:[root.item_id,'internal-missing']};
  const batch = {items:[root,optional,required], files:[], issues:[], environment_checks:[], capabilities:{can_select:true}};
  const html = renderToStaticMarkup(React.createElement(BatchSelectionStage,{batch,isSubmitting:false,onToggleOptional:()=>{}}));
  assert.match(html,/CurseForge 项目 #789/);
  assert.match(html,/CurseForge 文件 #67/);
  assert.match(html,/勾选后将解析/);
  assert.match(html,/CurseForge 项目 #123（文件 #45）、其他模组 需要此模组/);
  assert.doesNotMatch(html,/internal-/);
});

test('only exact errors visible in selection suppress the action banner', async t => {
  const server = await createServer({configFile:false, root:fileURLToPath(new URL('../', import.meta.url)),
    server:{middlewareMode:true,hmr:false,watch:null}, appType:'custom'});
  t.after(() => server.close());
  const {selectionShowsIssue} = await server.ssrLoadModule('/src/components/workspace/additions/BatchSelectionStage.tsx');
  const issue = {message:'请改选兼容的版本', severity:'blocker', item_ids:[]};
  const batch = {phase:'selection_ready', items:[{item_id:'dep'}], issues:[issue]};
  assert.equal(selectionShowsIssue(batch, issue.message), true);
  assert.equal(selectionShowsIssue(batch, '取消请求失败'), false);
  assert.equal(selectionShowsIssue({...batch, phase:'acquiring'}, issue.message), false);
  const scoped = changes => selectionShowsIssue({...batch, issues:[{...issue,...changes}]}, issue.message);
  assert.equal(scoped({item_ids:['dep']}), true);
  assert.equal(scoped({item_ids:['hidden']}), false);
  assert.equal(scoped({severity:'warning'}), false);
});
