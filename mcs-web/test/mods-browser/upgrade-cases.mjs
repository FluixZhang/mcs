import test from 'node:test';
import assert from 'node:assert/strict';

export function upgradeCases(fixture, mod, base) {
  test('status stream: a remote upgrade locks editing and an open progress dialog receives its final changed files', async t => {
    let upgrade=null;
    const {page,stream,mutations}=await fixture(t,{respond:url=>url.pathname === base+'/upgrades' ? upgrade : undefined});
    await page.waitForLoadState('networkidle');
    upgrade={id:'remote-u',instance_id:'fixture',file:'example.jar',revision:1,target:{provider:'mr',project_id:'remote',version_id:'two'},phase:'executing',analysis:null,edits:[],changed_files:[],accepted:[],message:null};
    stream.change('fixture','upgrade');
    await page.getByRole('button',{name:/^继续升级/}).click();
    assert.ok(await page.getByRole('button',{name:'添加模组',exact:true}).isDisabled());
    upgrade={...upgrade,phase:'completed',revision:2,changed_files:['remote-two.jar']};
    stream.change('fixture','upgrade','inventory');
    const dialog=page.getByRole('dialog',{name:'模组升级',exact:true});
    await dialog.getByText('remote-two.jar',{exact:true}).waitFor();
    await dialog.getByRole('button',{name:'完成',exact:true}).click();
    assert.ok(await page.getByRole('button',{name:'添加模组',exact:true}).isEnabled());
    assert.deepEqual(mutations,[]);
  });
  for (const hinted of [false, true]) test(`${hinted ? 'display association' : 'unlinked file'} requires explicit project confirmation before posting`, async t => {
    const target={project_id:'manual-project',name:'Chosen project',categories:[],authors:[]};
    const pagination={offset:0,limit:16,returned:1,total:1,has_more:false,max_reachable:null};
    const {page,mutations}=await fixture(t,{mods:[mod({platforms:hinted?[{provider:'modrinth',project_id:'manual-project'}]:[], upgrade_projects:[]})],respond:url=>{
      if(!url.pathname.startsWith('/api/catalog/mods/')) return undefined;
      if(url.pathname.endsWith('/capabilities')) return {available:true,supported_fields:['game_version','loader'],group_fields:[],category_modes:[],loaders:[{id:'fabric'}],limits:{limit:16,game_version_count:1,loader_count:1}};
      if(url.pathname.endsWith('/filters')) return {dictionary_errors:[],loaders:[{id:'fabric'}],game_versions:[{id:'1.21.1'}]};
      if(url.pathname.endsWith('/search')) return {hits:[target],pagination};
      if(url.pathname.endsWith('/versions')) return {versions:[{version_id:'chosen',name:'New release',game_versions:['1.21.1'],loaders:['fabric']}],pagination};
      return target;
    }});
    await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
    await page.getByRole('button',{name:'版本升级',exact:true}).click();
    if (!hinted) {
      await page.getByRole('dialog',{name:'选择对应项目'}).getByRole('button',{name:'查看详情',exact:true}).click();
      await page.getByRole('button',{name:'选择版本',exact:true}).click();
    }
    await page.getByRole('button',{name:'使用此版本升级'}).click();
    const confirm=page.getByRole('dialog',{name:'确认对应项目'});
    await confirm.getByText('example.jar',{exact:true}).waitFor();
    assert.deepEqual(mutations,[]);
    await confirm.getByRole('button',{name:'重新选择'}).click();
    await page.getByRole('button',{name:'使用此版本升级'}).click();
    const posted=page.waitForRequest(r=>r.url().endsWith('/mods/upgrades') && r.method()==='POST');
    await confirm.getByRole('button',{name:'确认并升级'}).click();
    assert.deepEqual((await posted).postDataJSON(),{file:'example.jar',sha512:'def',provider:hinted ? 'mr' : 'cf',project_id:'manual-project',version_id:'chosen',manual_project:true});
  });
  test('upgrade review persists individual decisions, retargets the main version and resumes without replay', async t => {
    const root = mod({platforms:[{provider:'modrinth',project_id:'project',version_id:'two'}],upgrade_projects:[{provider:'modrinth',project_id:'project'}]});
    const lib = mod({file:'lib.jar.disabled',enabled:false,name:'Library',mod_id:'lib',upgrade_projects:[{provider:'modrinth',project_id:'lib-project'}],platforms:[{provider:'modrinth',project_id:'lib-project',version_id:'lib1'}]});
    const pin = {provider:'mr',project_id:'project',version_id:'two'};
    const rootDestination = 'example-2.jar', nextDestination = 'example-3.jar', libDestination = 'library-2.jar.disabled';
    const issue = {id:'risk',code:'platform_version_mismatch',direction:'reverse',file:rootDestination,dependency:'modrinth:library',range:'6IzdThGc',providers:[{file:lib.file,version:'2'}],message:'已启用文件与指定发布 ID 不符'};
    let current = null;
    const initial = {id:'u1',instance_id:'fixture',file:root.file,revision:2,target:pin,phase:'review',edits:[{file:root.file,destination:rootDestination,target:pin,sha512:'candidate'}],changed_files:[],accepted:[],message:null,
      analysis:{changes:[{source:root.file,file:rootDestination,old_version:'2',version:'2',enabled:true}],issues:[issue],baseline:[],resolved:[],relations:[],cycles:[],required_acceptances:['risk']}};
    const posts = [];
    const {page} = await fixture(t,{mods:[root,lib],respond:url=>{
      if (!url.pathname.startsWith('/api/catalog/mods/')) return undefined;
      if (!url.pathname.endsWith('/versions')) return {project_id:'project',name:'Example'};
      return {versions:['two','three'].map(v=>({version_id:v,name:v,game_versions:['1.21.1'],loaders:['fabric'],release_type:'release'})),pagination:{offset:0,limit:16,returned:2,total:2,has_more:false}};
    }});
    await page.route(/\/mods\/upgrades(?:\/.*)?$/, async route => {
      const req=route.request(), path=new URL(req.url()).pathname;
      if (req.method() === 'POST') {
        const body=req.postDataJSON(); posts.push({path,body});
        if(path===base+'/upgrades') current=initial;
        else if (path.endsWith('/plan')) {
          const rootChange={...initial.analysis.changes[0],file:nextDestination,version:'3'};
          const edits=[{...initial.edits[0],destination:nextDestination,target:{...pin,version_id:'three'}}];
          const changes=[rootChange];
          const linked=body.edits.find(e=>e.file===lib.file);
          if(linked) {
            edits.push({file:lib.file,destination:libDestination,target:{provider:'mr',project_id:'lib-project',version_id:linked.version_id},sha512:'lib-new'});
            changes.push({source:lib.file,file:libDestination,old_version:'1',version:'2',enabled:false});
          }
          current={...current,edits,target:edits[0].target,revision:current.revision+1,accepted:[],analysis:{...current.analysis,changes,issues:[linked ? {...issue,file:nextDestination,providers:[{file:libDestination,version:'2'}]} : {...issue,file:nextDestination,code:'platform_missing_required',providers:[],previous_providers:[{file:lib.file,version:'1'}]}]}};
        }
        else if(path.endsWith('/decisions')) current={...current,revision:current.revision+1,accepted:body.accepted};
        else if(path.endsWith('/confirm')) current={...current,revision:current.revision+1,phase:'completed',changed_files:[nextDestination]};
        else throw Error(`unexpected POST ${path}`);
      }
      return route.fulfill({body:JSON.stringify(current),contentType:'application/json'});
    });
    await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
    await page.getByRole('button',{name:'版本升级',exact:true}).click();
    const installed=page.locator('article').filter({hasText:'当前版本'});
    await installed.getByRole('button',{name:'使用此版本升级'}).click();
    const dialog=page.getByRole('dialog',{name:'模组升级',exact:true});
    const revise=dialog.getByRole('button',{name:'改选主版本'});
    await dialog.getByText(`${root.file} → ${rootDestination}`,{exact:true}).waitFor();
    assert.deepEqual(posts[0],{path:base+'/upgrades',body:{file:root.file,sha512:root.hashes.sha512,...pin}});
    assert.ok(await dialog.getByRole('button',{name:'还有 1 项待决定'}).isDisabled());
    assert.equal(await dialog.getByRole('combobox').count(),0);
    await dialog.getByText('指定发布 ID：6IzdThGc',{exact:true}).waitFor();
    await revise.click();
    await page.getByRole('button',{name:'更新升级计划',exact:true}).nth(1).click();
    await page.getByRole('dialog',{name:'改选主版本',exact:true}).waitFor({state:'hidden'});
    assert.deepEqual(posts[1],{path:base+'/upgrades/u1/plan',body:{revision:2,edits:[{file:root.file,...pin,version_id:'three'}]}});
    await dialog.getByRole('button',{name:'调整 Library 的版本'}).click();
    await page.getByRole('button',{name:'更新升级计划',exact:true}).first().click();
    await dialog.getByText(`${lib.file} → ${libDestination}`,{exact:true}).waitFor();
    assert.deepEqual(posts[2].body,{revision:3,edits:[{file:lib.file,provider:'mr',project_id:'lib-project',version_id:'two'}]});
    await dialog.getByRole('button',{name:'调整 Library 的版本'}).click();
    await page.getByRole('dialog',{name:'选择联动版本'}).getByRole('button',{name:'返回升级计划'}).click();
    await dialog.getByRole('button',{name:'撤回联动'}).click();
    await dialog.getByText(`${lib.file} → ${libDestination}`,{exact:true}).waitFor({state:'hidden'});
    assert.deepEqual(posts[3].body,{revision:4,edits:[]});
    await dialog.getByRole('button',{name:'接受此风险'}).click();
    await dialog.getByRole('button',{name:'撤回接受'}).waitFor();
    assert.deepEqual(posts[4],{path:base+'/upgrades/u1/decisions',body:{revision:5,accepted:['risk']}});
    assert.equal(await dialog.getByRole('button',{name:/^关闭|稍后查看/}).count(),0);
    await dialog.getByRole('button',{name:'最小化模组升级'}).click();
    assert.ok(await page.getByRole('button',{name:'添加模组',exact:true}).isDisabled());
    await page.reload(); await page.getByRole('button',{name:/继续升级/}).click();
    await dialog.getByRole('button',{name:'执行升级'}).click();
    const completed=dialog.locator('section').filter({has:page.getByRole('heading',{name:'已更改文件'})});
    await completed.locator('p').waitFor();
    assert.deepEqual(await completed.locator('p').allTextContents(),[nextDestination]);
    assert.deepEqual(posts.slice(5),[{path:base+'/upgrades/u1/confirm',body:{revision:6,accepted:['risk']}}]);
    await dialog.getByRole('button',{name:'完成',exact:true}).click();
    assert.ok(await page.getByRole('button',{name:'添加模组',exact:true}).isEnabled());
  });
  for (const uncertain of [false,true]) test(`direct dependencies in review: ${uncertain ? 'uncertainty is not a linked upgrade' : 'no decision required'}`, async t => {
    const root=mod(), fabric=mod({name:'Fabric API',file:'fabric.jar'}), pin={provider:'mr',project_id:'project',version_id:'two'};
    const provider={file:fabric.file,version:'1',sha512:'lib'};
    const relation={file:root.file,dependency:'modrinth:fabric-api',range:'*',kind:'required',providers:[provider]};
    const issue={id:'unknown',code:'platform_declarations_unknown',direction:'reverse',file:root.file,dependency:'',range:'',providers:[provider],message:'无法核实此平台版本的依赖声明'};
    const view={id:'clean',instance_id:'fixture',file:root.file,revision:1,target:pin,phase:'review',edits:[{file:root.file,destination:root.file,target:pin,sha512:'new'}],changed_files:[],accepted:[],message:null,
      analysis:{changes:[{source:root.file,file:root.file,old_version:'1',version:'2',enabled:true}],issues:uncertain?[issue]:[],baseline:[],resolved:[],cycles:[],required_acceptances:uncertain?[issue.id]:[],relations:[relation,
        {...relation,file:fabric.file,dependency:'internal-module'}, {...relation,file:fabric.file,dependency:'transitive',providers:[{...provider,file:'other.jar'}]}, {...relation,kind:'optional',dependency:'optional-mod'}]}};
    const {page}=await fixture(t,{mods:[root,fabric],respond:url=>url.pathname===base+'/upgrades' || url.pathname===base+'/upgrades/clean' ? view : undefined});
    await page.getByRole('button',{name:/继续升级/}).click();
    const dialog=page.getByRole('dialog',{name:'模组升级',exact:true});
    await dialog.getByText('已静态匹配的直接依赖 · 1').click();
    await dialog.getByText(/modrinth:fabric-api · 仅指定项目，未限定版本/).waitFor();
    assert.equal(await dialog.getByRole('combobox').count(),0);
    assert.equal(await dialog.getByRole('button',{name:/调整 .* 的版本/}).count(),0);
    assert.equal(await dialog.getByText(/internal-module|transitive|optional-mod/).count(),0);
    assert.equal(await dialog.getByText(`${root.file} → ${root.file}`).count(),0);
    if (uncertain) { assert.ok(await dialog.getByRole('button',{name:'还有 1 项待决定'}).isDisabled()); return; }
    await page.route('**/clean/confirm',route=>route.fulfill({json:{...view,revision:2,phase:'completed',changed_files:[root.file]}}));
    const confirmed=page.waitForRequest(r=>r.method()==='POST' && r.url().endsWith('/clean/confirm'));
    await dialog.getByRole('button',{name:'执行升级'}).click();
    assert.deepEqual((await confirmed).postDataJSON(),{revision:1,accepted:[]});
    await dialog.getByRole('heading',{name:'已更改文件'}).waitFor();
  });
}
