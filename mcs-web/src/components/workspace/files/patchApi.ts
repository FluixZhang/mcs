export const patchPhases: Record<string,string> = {
  uploading: '上传文件', extracting: '解压文件', analyzing: '分析冲突', awaiting_confirmation: '待确认',
  copying: '复制文件', reanalyzing: '模组信息分析', cleaning: '清理工作区', succeeded: '已完成', failed: '失败', cancelled: '已取消',
};
export type PatchItem = {path:string; size:number; conflict:boolean};
export type PatchTask = {operation_id:string; filename:string; phase:string; completed:number; total:number|null; items?:PatchItem[]; error?:string};
export type Decision = 'skip'|'overwrite';
export const isTerminal = (phase:string) => ['succeeded','failed','cancelled'].includes(phase);
const base = (id:string) => `/api/instances/${encodeURIComponent(id)}/patches`;
async function request<T>(url:string, init: RequestInit = {}):Promise<T> {
  const response = await fetch(url, {cache:'no-store', ...init, headers:{'X-MCS-Request':'1', ...init.headers}});
  const body = await response.json().catch(()=>null);
  if (!response.ok) throw new Error(body?.message || `请求失败（HTTP ${response.status}）`);
  return body as T;
}
const post = (body:unknown):RequestInit => ({method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
export const activePatch = (id:string, signal:AbortSignal) => request<{operation_id:string|null}>(base(id)+'/active',{signal});
export const readPatch = (id:string, op:string, signal:AbortSignal) => request<PatchTask>(`${base(id)}/${encodeURIComponent(op)}`,{signal});
export const createPatch = (id:string, file:File) => request<{operation_id:string}>(base(id),post({filename:file.name,size:file.size}));
// XHR exposes browser-side byte progress while the server receives the ZIP.
// Resolution of upload progress does not imply extraction or commit success.
export function uploadPatch(id:string, op:string, file:File, progress:(bytes:number)=>void):Promise<void> {
  return new Promise((resolve,reject)=>{
    const xhr = new XMLHttpRequest();
    xhr.open('PUT',`${base(id)}/${encodeURIComponent(op)}/upload`);
    xhr.setRequestHeader('Content-Type','application/zip');
    xhr.setRequestHeader('X-MCS-Request','1');
    xhr.responseType='json';
    xhr.upload.onprogress=e=>progress(e.loaded);
    xhr.onerror=()=>reject(new Error('上传连接中断，请核对任务状态'));
    xhr.onabort=()=>reject(new Error('上传已中止'));
    xhr.onload=()=>xhr.status >= 200 && xhr.status < 300 ? resolve() : reject(new Error(xhr.response?.message || `上传失败（HTTP ${xhr.status}）`));
    xhr.send(file);
  });
}
export const cancelPatch = (id:string, op:string) => request(`${base(id)}/${encodeURIComponent(op)}/cancel`,post({}));
export const confirmPatch = (id:string, op:string, decisions:Map<string,Decision>) => request(`${base(id)}/${encodeURIComponent(op)}/confirm`,post({decisions:Array.from(decisions,([path,resolution])=>({path,resolution}))}));
