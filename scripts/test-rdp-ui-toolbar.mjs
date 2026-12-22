export function toolbar({en,evaluate,find,click}) {
  const bar=".rdp-view .bar button"
  const panel=".rdp-view aside button"
  const more=()=>click(bar,en?"More":"更多")
  return {
    async action(label) {
      if(await evaluate("!!("+find(bar,label)+")")) await click(bar,label)
      else {await more();await click(panel,label)}
    },
    more,
    async diagnostics() {
      await more()
      await click(panel,en?"Display and diagnostics":"显示与诊断")
    },
  }
}
