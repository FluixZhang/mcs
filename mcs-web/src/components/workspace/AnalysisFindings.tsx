/** The summary and details must report the same count; coverage notes are not issues. */
export function AnalysisFindings({ issues, notes = [] }: { issues: string[]; notes?: string[] }) {
  return <div className="w-full min-w-0 max-w-[64ch] space-y-1.5 text-xs leading-5 [overflow-wrap:anywhere]">
    {issues.length > 0 && <>
      <p className="font-semibold text-[#e6c68e]">需关注 {issues.length} 项</p>
      <ol className="space-y-1.5" aria-label="分析问题">{issues.map((issue, index) =>
        <li key={index} className="flex items-baseline gap-2 border-l-2 border-[#71613c] bg-[#23251c] px-2 py-1 text-[#d8d4bc]">
          <span aria-hidden="true" className="shrink-0 font-mono-code text-[#c3af81]">{index + 1}.</span><span>{issue}</span>
        </li>)}
      </ol>
    </>}
    {notes.map(note => <p key={note} className="text-[#a5b49a]">{note}</p>)}
  </div>;
}
