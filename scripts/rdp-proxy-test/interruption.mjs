// Passive counters only. No data listeners, buffering, paths, headers or IDs.
// The private harness loads this module as its TLS entry point.
import {subscribe} from "node:diagnostics_channel"
import {appendFileSync} from "node:fs"

const content = path => path?.endsWith("/content")
const record = (...fields) => appendFileSync("relay.log", fields.join(" ")+"\n")
subscribe("http.server.request.start", ({request, response}) => {
  if (!content(request.url)) return
  response.once("close", () => record(request.method, "downstream",
    Number(request.complete), Number(response.writableFinished)))
})
// Node 24 emits request.start after the body finishes. A truncated PUT
// never reaches that point, so attach the close observer at creation.
subscribe("http.client.request.created", ({request}) => {
  if (!content(request.path)) return
  request.once("close", () => record(request.method, "upstream",
    Number(request.writableFinished), Number(Boolean(request.res?.complete))))
})
await import("../rdp-proxy-test/proxy.mjs")
