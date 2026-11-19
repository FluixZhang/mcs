import { messageTextRuns } from './richText';

export function MessageRichText({ component, fallback }: { component: unknown; fallback: string }) {
  return <span className="whitespace-pre-wrap break-words [overflow-wrap:anywhere]">
    {messageTextRuns(component, fallback).map((run, index) => <span key={index} style={{
      color: run.color,
      fontWeight: run.bold ? 700 : undefined,
      fontStyle: run.italic ? 'italic' : undefined,
      textDecoration: [run.underlined && 'underline', run.strikethrough && 'line-through'].filter(Boolean).join(' ') || undefined,
    }}>{run.text}</span>)}
  </span>;
}
