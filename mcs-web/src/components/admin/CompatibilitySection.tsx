import { Fragment, useState } from 'react';
import { features, getCell, loaders, versions } from '../../data/compatibilityMatrix';
import { equalReleaseRanges } from '../../data/compatibilityRanges';

const names = { forge: 'Forge', fabric: 'Fabric', neoforge: 'NeoForge' };
const colors = { '支持': 'text-[#a6d58a]', '未验证': 'text-[#e5c158]', '不支持': 'text-[#ffa99c]' };
const releases = [...versions].sort((a, b) => b.localeCompare(a, 'en', { numeric: true }));
const ranges = equalReleaseRanges(releases, mc => JSON.stringify(features.map(f => loaders.map(l => getCell(mc, l, f).status))));
const rangeKey = (group: string[]) => `${group[group.length - 1]}–${group[0]}`;
const menus = [...new Set(features.map(feature => feature.menu))];
type Loader = typeof loaders[number];

export function CompatibilitySection() {
  const [selection, setSelection] = useState(releases[0]);
  const [detail, setDetail] = useState<{ feature: string; loader: Loader } | null>(null);
  const selectedVersions = ranges.find(group => rangeKey(group) === selection) ?? [selection];
  const mc = selectedVersions[0]; // Every member has the same status; evidence is shown separately below.
  return (
    <section className="p-4 space-y-4" aria-labelledby="compatibility-title">
      <div>
        <h2 id="compatibility-title" className="ui-panel-title">功能兼容矩阵</h2>
        <p className="mt-2 text-sm text-[#a4ad9f]">按实例菜单比较各加载器的功能。「支持」指在说明列出的条件下可用；「未验证」不代表不能用。点击状态查看适用的构建或依据。</p>
      </div>
      <label className="inline-flex items-center gap-3 text-sm">MC 版本
        <select className="ui-btn" value={selection} onChange={e => { setSelection(e.target.value); setDetail(null); }}>
          <optgroup label="精确版本">{releases.map(v => <option key={v}>{v}</option>)}</optgroup>
          {ranges.length > 0 && <optgroup label="结论相同的连续版本">{ranges.map(group => {
            const value = rangeKey(group);
            return <option key={value} value={value}>{group[group.length - 1]} 至 {group[0]}</option>;
          })}</optgroup>}
        </select>
      </label>
      <div className="overflow-x-auto border border-[#3b4238]">
        <table className="w-full min-w-[30rem] text-sm border-collapse">
          <caption className="sr-only">MC {selection} 各加载器的实例功能支持情况</caption>
          <thead className="bg-[#252b22]"><tr><th scope="col" className="text-left p-3">实例功能</th>{loaders.map(l => <th scope="col" key={l} className="p-2">{names[l]}</th>)}</tr></thead>
          {menus.map(menu => <tbody key={menu}>
            <tr><th scope="rowgroup" colSpan={4} className="bg-[#1f241c] px-3 py-2 text-left text-[#e5c158]">{menu}</th></tr>
            {features.filter(f => f.menu === menu).map(f => <Fragment key={f.id}>
              <tr className="border-t border-[#343a30]">
                <th scope="row" className="px-3 py-2 text-left font-normal">{f.label}</th>
                {loaders.map(l => {
                  const { status } = getCell(mc, l, f);
                  const open = detail?.feature === f.id && detail.loader === l;
                  return <td key={l} className="text-center"><button type="button" aria-label={`${menu} · ${f.label} · ${names[l]}：${status}`} aria-expanded={open}
                    className={`p-2 underline decoration-dotted underline-offset-4 ${colors[status]}`}
                    onClick={() => setDetail(open ? null : { feature: f.id, loader: l })}>{status}</button></td>;
                })}
              </tr>
              {detail?.feature === f.id && <tr><td colSpan={4} className="bg-[#232921] px-4 py-3 text-[#cdd7c5]">
                <strong>{names[detail.loader]} · {f.label}</strong>
                {selectedVersions.map(v => <p key={v} className="mt-1">MC {v}：{getCell(v, detail.loader, f).note}</p>)}
              </td></tr>}
            </Fragment>)}
          </tbody>)}
        </table>
      </div>
    </section>
  );
}
