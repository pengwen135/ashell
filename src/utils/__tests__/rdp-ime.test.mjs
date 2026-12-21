import assert from "node:assert/strict"
import { test } from "node:test"
import { createRdpIme } from "../rdpIme.ts"

function fixture() {
  const sent = [], queue = []
  let active = true
  const ime = createRdpIme(() => active, text => sent.push(text), fn => queue.push(fn))
  function begin() {
    ime.start()
    ime.input("zhong", true, "insertCompositionText")
  }
  return {
    ime, sent, begin,
    focus(value) { active = value },
    tick() { for (const fn of queue.splice(0)) fn() },
  }
}

test("last input still composing, final input before/after end, and repeated characters", () => {
  const { ime, sent, begin, tick } = fixture()
  begin()
  ime.input("中", true, "insertCompositionText")
  ime.end("中")
  tick()
  assert.deepEqual(sent, ["中"])
  begin()
  ime.end("中")
  ime.input("中", false, "insertText")
  begin()
  ime.input("中", false, "insertText")
  assert.deepEqual(sent, ["中", "中"])
  ime.end("中")
  tick()
  ime.input("中", false, "insertFromComposition")
  ime.nextEdit()
  ime.input("中", false, "insertText")
  assert.deepEqual(sent, Array(4).fill("中"))
})

test("empty end cancels preedit and orphan composition events never commit", () => {
  const { ime, sent, begin, tick } = fixture()
  begin()
  ime.end("")
  ime.input("zhong", false, "insertText")
  ime.input("zhong", false, "insertCompositionText")
  ime.end("迟")
  ime.input("迟", false, "insertText")
  tick()
  assert.deepEqual(sent, [])
})

test("a later ordinary edit with identical text is not a final input", () => {
  const { ime, sent, begin, tick } = fixture()
  begin()
  ime.end("同")
  tick()
  ime.input("同", false, "insertText")
  assert.deepEqual(sent, ["同", "同"])
})

test("blur, reset and late callbacks cannot publish into another focused desktop", () => {
  const { ime, sent, begin, tick, focus } = fixture()
  begin()
  ime.reset()
  ime.input("旧", false, "insertText")
  ime.end("旧")
  ime.input("旧", false, "insertText")
  begin()
  ime.end("旧")
  ime.reset()
  begin()
  ime.end("新")
  tick()
  assert.deepEqual(sent, ["新"])
  begin()
  ime.end("撤")
  focus(false)
  tick()
  ime.input("外", false, "insertText")
  begin()
  focus(true)
  ime.end("外")
  tick()
  assert.deepEqual(sent, ["新"])
})

test("plain input and composition preserve Unicode at the UTF-16 chunk boundary", () => {
  const { ime, sent, begin, tick } = fixture()
  const prefix = "字".repeat(999), text = prefix + "😀尾"
  ime.input(text, false, "insertText")
  begin()
  ime.end(text)
  tick()
  assert.deepEqual(sent, [prefix, "😀尾", prefix, "😀尾"])
})
