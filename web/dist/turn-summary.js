import {el} from './lib.js';

export function checkSummary(question) {
  // Only fold the checker's diagnostic. Ordinary questions need an answer.
  if (!question.startsWith('whether the goal was met could not be settled:')) return null;
  const calls = question.match(/\[TOOL_CALLS\]read_result\[ARGS\]/g)?.length || 0;
  return 'Goal unverified' + (calls ? ' · '+calls+' read_result '+(calls===1?'request':'requests') : ' · Check inconclusive');
}

export function disclosure(label, text) {
  return el('details',{class:'turn-details'},el('summary',{},label),el('pre',{},text));
}

export function turnDetails(turn) {
  const files=turn.files_changed || [];
  const count=(n,label)=>n+' '+label+(n===1?'':'s');
  const summary=[
    files.length && count(files.length,'file')+' written',
    count(turn.steps,'step'),
    turn.delegated?.length && count(turn.delegated.length,'sub-agent'),
    turn.compactions && count(turn.compactions,'compaction'),
  ].filter(Boolean).join(' · ');
  const info=[...files,turn.input_tokens+' tokens in · '+turn.output_tokens+' out'];
  return disclosure(summary,info.join('\n'));
}
