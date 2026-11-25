import test from 'node:test';
import assert from 'node:assert/strict';
import { analyzeMod, installedVersion } from '../src/components/workspace/modAnalysis.ts';

const cf = {source:'curseforge',dependency_id:'curseforge:123',status:'project_match'};
const mr = {source:'modrinth',dependency_id:'modrinth:abc@xyz',status:'release_id_mismatch'};
const dep = (ev, status, kind='depends') => ({kind, mod_id:ev.dependency_id, status});
const mod = (outgoing = [], dependencies = []) => ({diagnosis:{dependencies,compatible:true},dependency_relations:{available:true,outgoing}});

test('one file retains every verified finding with its source, ignoring the aggregate provider', () => {
  const item = mod([{...cf,kind:'required',target_file:'lib.jar',status:'mixed',evidence:[mr,cf,{source:'file',status:'missing'}]}], [dep(mr,'release_id_mismatch'),dep(cf,'satisfied'),dep({...cf,dependency_id:'curseforge:145'},'disabled')]);
  item.version='1.0'; item.verified_modrinth_release={version_number:'1.0+fabric'};
  const groups = [{kind:'mod_id',key:'core',files:['a','b'],enabled_count:1}];
  assert.deepEqual(analyzeMod(item,groups),{attention:true,notes:[],issues:[
    '本地模组重复：顶层 ID core · 1/2 份启用',
    '本地依赖与 Modrinth 声明的发布版本不一致：lib.jar']});
});

test('only actionable client-only guidance is an analysis problem', () => {
  const client = {...mod(), enabled:true, environment:'client_only'};
  assert.deepEqual(analyzeMod(client).issues, ['考虑禁用客户端模组']);
  assert.equal(analyzeMod(client).attention, true);
  assert.equal(analyzeMod({...client, enabled:false}).attention, false);
  assert.equal(analyzeMod({...client, diagnosis:{metadata_assessment:{required_by:[{file:'server.jar'}]}}}).attention, false);
});
test('undeclared environment does not add a finding or an extra note', () => {
  const item = mod();
  const expected = analyzeMod(item);
  item.diagnosis.metadata_assessment = {compatible:null, server_compatible:null};
  assert.deepEqual(analyzeMod(item), expected);
});

test('unknown and unavailable evidence is never a mismatch or a clean verdict', () => {
  assert.deepEqual(analyzeMod({}).notes,['未分析']);
  assert.match(analyzeMod({diagnosis:{}}).notes[0], /Modrinth 依赖未评估/);
  const item=mod([{...mr,kind:'required',status:'unknown',target_file:'lib.jar'}],[dep(mr,'release_id_mismatch')]);
  item.verified_modrinth_release={version_number:null}; item.version='1.0';
  assert.deepEqual(analyzeMod(item).issues,['Modrinth 依赖匹配证据不足：lib.jar']);
  item.dependency_relations={available:true,outgoing:[],outgoing_partial:true,outgoing_issues:['平台未提供直接关系字段']};
  assert.ok(analyzeMod(item).notes.includes('平台未提供直接关系字段'));
  assert.deepEqual(analyzeMod(mod()), {attention:false,issues:[],notes:['未在 modrinth 找到模组信息。']});
});

test('a verified release without declarations shows only the clean status unless another issue exists', () => {
  const item = {...mod(),verified_modrinth_release:{version_number:'1.0'}};
  assert.deepEqual(analyzeMod(item), {attention:false, issues:[], notes:['无异常']});
  const result = analyzeMod({...item,parse_error:'invalid archive'});
  assert.equal(result.attention, true);
  assert.deepEqual(result.notes, []);
});

test('inventory-wide absence proof refines an unresolved display edge; missing optional files are not problems',()=>{
  assert.deepEqual(analyzeMod(mod([{...mr,status:'unknown',kind:'required'}],[dep(mr,'missing')])).issues,['未匹配到 Modrinth 声明的依赖']);
  assert.deepEqual(analyzeMod(mod([{...cf,status:'disabled',kind:'optional'}],[dep(cf,'no_problem','recommends')])).issues,[]);
  assert.deepEqual(analyzeMod(mod([{...cf,status:'no_problem',kind:'incompatible'}],[dep(cf,'unknown','breaks')])).issues,[]);
});

test('mismatch labels show only the requested and local numbers on the same evidence and target', () => {
  const edge = (target_file,evidence) => ({...cf,status:'mixed',kind:'required',target_file,requested_version:'unrelated',evidence});
  const item = mod([
    edge('lib-a.jar',[cf,{...mr,requested_version:'2.0',local_release_version:'1.5',target_version:'descriptor'}]),
    edge('lib-b.jar',[{...mr,status:'version_mismatch',requested_version:'3.0',target_version:'2.1'}]),
    edge('lib-c.jar',[{...mr,requested_version:'xyz',target_release_id:'secret',local_release_version:'secret'}]),
    edge('matching.jar',[{...mr,status:'exact_match',requested_version:'4.0',target_version:'4.0-Fabric'}])
  ]);
  assert.deepEqual(analyzeMod(item).issues,[
    '本地依赖与 Modrinth 声明的发布版本不一致：lib-a.jar（要求 2.0，本地 1.5）',
    '本地依赖文件与 Modrinth 指定的文件不一致：lib-b.jar（要求 3.0，本地 2.1）',
    '本地依赖与 Modrinth 声明的发布版本不一致：lib-c.jar']);
});

test('verified release labels are authoritative display values, not compatibility verdicts', () => {
  const item = {...mod(),version:'2.4',verified_modrinth_release:{version_number:'1.20.1-fabric-2.4'}};
  assert.equal(installedVersion(item), '1.20.1-fabric-2.4');
  assert.deepEqual(analyzeMod(item).issues, []);
  assert.equal(installedVersion({...item, verified_modrinth_release:{version_number:' '}}), '2.4');
  assert.equal(installedVersion({version:'2.4',platforms:[{provider:'modrinth',version_number:'unverified'}]}), '2.4');
});

test('19 absent conflicts never inflate counts, even if the legacy report says unknown', () => {
  const rows = Array.from({length:19}, (_,i) => ({...mr,dependency_id:`modrinth:borderless${i}`,kind:'incompatible',target_file:null,status:'no_problem'}));
  const report = rows.map(row => dep(row,'unknown','breaks'));
  assert.deepEqual(analyzeMod(mod(rows,report)).issues, []);
  assert.deepEqual(analyzeMod(mod([],report)).issues, []);
  rows.push({...mr,kind:'incompatible',status:'conflict',target_file:'active.jar'});
  assert.deepEqual(analyzeMod(mod(rows,report)).issues, ['已启用 Modrinth 声明的冲突模组：active.jar']);
});

test('two distinct missing dependencies without public names are two findings', () => {
  const rows = ['a','b'].map(id=>({...mr,kind:'required',dependency_id:`modrinth:${id}`,status:'missing'}));
  assert.deepEqual(analyzeMod(mod(rows)).issues, ['未匹配到 Modrinth 声明的依赖','未匹配到 Modrinth 声明的依赖']);
});
