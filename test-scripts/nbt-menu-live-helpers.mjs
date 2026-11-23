// UI helpers for the explicitly opted-in world-data-edit-live-smoke only.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {isDeepStrictEqual} from 'node:util';

export const row=(scope,name,tag)=>scope.getByRole('treeitem',{name:`${name || '根'} (${tag})`,exact:true});
const item=(page,label)=>page.getByRole('menu').getByRole('menuitem',{name:label,exact:true});
export async function menuAction(page,target,label){
  await target.click({button:'right'});await item(page,label).click();
}
export async function assertReadonly(page,target){
  await target.click({button:'right'});
  // A readonly viewer can suppress the menu or show disabled mutation actions.
  for(const label of ['编辑值','添加子节点','在前面插入','在后面插入','重命名','替换类型','剪切','粘贴','删除']){
    const action=item(page,label);assert.ok(!await action.count() || await action.isDisabled(),`${label} enabled in readonly preview`);
  }
  assert.equal(await page.getByRole('dialog').count(),0);
  await page.keyboard.press('Escape');
}

// Resolve opaque node IDs against what the browser actually read, not guesses
// about parser numbering. Bind each one-shot request to path, revision, snapshot,
// node (and copy source), exact operation and fields before passing it to HTTP.
export function readLedger(page){
  const reads=[];
  page.on('response',res=>{
    const u=new URL(res.url());
    if(res.request().method()!=='GET' || !u.pathname.endsWith('/nbt') || !res.ok())return;
    reads.push(res.json().then(j=>!j.page?null:{endpoint:u.pathname,path:u.searchParams.get('path'),
      revision:j.revision,snapshot:j.snapshot,nodes:[j.page.node,...j.page.children]}).catch(()=>null));
  });
  return async (permit,body)=>{
    if(!body || !permit || body.path!==permit.path || !body.expected_revision)return false;
    if(permit.content!==undefined)return isDeepStrictEqual(body,{path:permit.path,expected_revision:body.expected_revision,content:permit.content});
    const read=(await Promise.all(reads)).filter(r=>r && r.path===permit.path && r.endpoint===permit.endpoint &&
      r.revision===body.expected_revision && r.snapshot===body.snapshot);
    const matches=(id,name)=>Number.isSafeInteger(id) && read.some(r=>r.nodes.some(n=>n.id===id && (n.name||'')===name));
    if(!matches(body.node,permit.target) || (permit.source!==undefined && !matches(body.source_node,permit.source)))return false;
    return isDeepStrictEqual(body,{path:permit.path,expected_revision:body.expected_revision,snapshot:body.snapshot,node:body.node,
      ...(permit.source!==undefined && {source_node:body.source_node}),...permit.mutation});
  };
}

function named(tag,name){const n=Buffer.from(name);const hdr=Buffer.alloc(3);hdr[0]=tag;hdr.writeUInt16BE(n.length,1);return Buffer.concat([hdr,n]);}
const end=Buffer.from([0]);
function group(name,child){return Buffer.concat([named(10,name),...(child?[named(3,child),Buffer.from([0,0,1,157])]:[]),end]);} // Int 413

// Append a new compound, add/rename a nested Int, copy/paste the *subtree*,
// remove the original leaf, then remove both groups. Compare complete inflated
// bytes after EVERY save, including unrelated tags and the independent copy.
export async function structuralRoundTrip(page,{path,endpoint,baseline,readDisk,confirm,evidence,label}){
  assert.equal(baseline.at(-1),0,'fixture root must end with TAG_End');
  const prefix=baseline.subarray(0,-1),parent='SmokeGroup',clone='SmokeClone',leaf='SmokeLeaf',renamed='SmokeRenamed';
  const root=row(page,'','Compound'),branch=row(page,parent,'Compound');
  const dialog=caption=>page.getByRole('dialog').filter({has:page.getByRole('button',{name:caption,exact:true})}).last();
  const nested=async name=>{
    const toggle=branch.getByRole('button',{name:/^(展开|折叠)$/});await toggle.waitFor();
    if(await toggle.getAttribute('aria-expanded')==='false')await toggle.click();
    return row(branch.locator('..'),name,'Int');
  };
  async function save(target,mutation,groups,source){
    const button=mutation.op==='remove'?'确认删除':'保存',d=dialog(button);
    if(mutation.tag)await d.getByRole('combobox',{name:/^类型/}).selectOption(mutation.tag);
    if(mutation.name)await d.getByLabel('名称',{exact:true}).fill(mutation.name);
    if(mutation.value)await d.getByRole('textbox',{name:/^新值/}).fill(mutation.value);
    const targetTag=[parent,clone,''].includes(target)?'Compound':'Int';
    await confirm(page,d,button,{endpoint,path,target,targetTag,source,mutation});
    const actual=await readDisk(),expected=Buffer.concat([prefix,...groups,end]);
    assert.ok(actual.equals(expected),`${label}: disk mismatch after ${mutation.op} ${mutation.name||target}`);
    evidence.push({label,...mutation,target,sha256:createHash('sha256').update(actual).digest('hex')});
  }
  await menuAction(page,root,'添加子节点');await save('',{op:'insert',tag:'Compound',name:parent},[group(parent)]);
  await menuAction(page,branch,'添加子节点');await save(parent,{op:'insert',tag:'Int',name:leaf,value:'413'},[group(parent,leaf)]);
  await menuAction(page,await nested(leaf),'重命名');await save(leaf,{op:'rename',name:renamed},[group(parent,renamed)]);
  await menuAction(page,branch,'复制');await menuAction(page,root,'粘贴');
  await save('',{op:'copy',name:clone},[group(parent,renamed),group(clone,renamed)],parent);
  await menuAction(page,await nested(renamed),'删除');await save(renamed,{op:'remove'},[group(parent),group(clone,renamed)]);
  const copied=row(page,clone,'Compound');await copied.getByRole('button',{name:'展开',exact:true}).click();
  await row(copied.locator('..'),renamed,'Int').getByText('413',{exact:true}).waitFor();
  await page.screenshot({path:`structural-${label}.png`});
  await menuAction(page,copied,'删除');await save(clone,{op:'remove'},[group(parent)]);
  await menuAction(page,branch,'删除');await save(parent,{op:'remove'},[]);
}
