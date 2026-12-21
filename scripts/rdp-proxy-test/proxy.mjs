// Loopback TLS terminator for this test only. No ambient proxy, disk cache or access log.
import https from "node:https"
import http from "node:http"
import { readFileSync } from "node:fs"
import { createInterface } from "node:readline"
import { once } from "node:events"

const input = createInterface({input:process.stdin})
const [line] = await once(input,"line")
const {port,key} = JSON.parse(line)
if (!Number.isInteger(port) || port < 1 || port > 65535) throw Error("Bad upstream")
const server = https.createServer({cert:readFileSync("cert.pem"),key,minVersion:"TLSv1.2"})
const host = "127.0.0.1"
const authority = () => host+":"+server.address().port
const stream = "/api/rdp/stream"
function relay(req, upgrade=false) {
  const headers = {...req.headers,"x-forwarded-proto":"https"}
  for (const field of ["forwarded","x-forwarded-host","x-forwarded-for","proxy-authorization",
                       "connection","upgrade","transfer-encoding"]) delete headers[field]
  if (upgrade) Object.assign(headers,{connection:"Upgrade",upgrade:"websocket"})
  return http.request({host,port,path:req.url,method:req.method,headers,agent:false})
}
server.on("request",(req,res)=>{
  if (req.headers.host!==authority() ||
      !(req.url==="/health" || req.url==="/api/hosts" || req.url.startsWith("/api/rdp/") ||
        req.url==="/rdp-wasm/rdp_web_bg.wasm")) return res.writeHead(403).end()
  if (Number(req.headers["content-length"])>16*1024*1024) return res.writeHead(413).end()
  const dst=relay(req)
  dst.on("error",()=>res.destroy())
  req.on("error",()=>dst.destroy())
  res.on("close",()=>{ if(!res.writableFinished) dst.destroy() })
  dst.on("response",reply=>{
    res.writeHead(reply.statusCode,reply.headers)
    reply.on("error",()=>res.destroy())
    reply.pipe(res)
  })
  req.pipe(dst)
})
server.on("upgrade",(req,socket,head)=>{
  socket.on("error",()=>socket.destroy())
  if(req.headers.host!==authority() || req.url!==stream ||
     req.headers.upgrade?.toLowerCase()!=="websocket") return socket.destroy()
  const dst=relay(req,true)
  dst.on("error",()=>socket.destroy())
  dst.on("response",reply=>{
    reply.resume()
    socket.end("HTTP/1.1 "+reply.statusCode+" Rejected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
  })
  dst.on("upgrade",(reply,peer,tail)=>{
    peer.on("error",()=>peer.destroy())
    socket.on("close",()=>peer.destroy())
    peer.on("close",()=>socket.destroy())
    let response = "HTTP/1.1 101 Switching Protocols\r\n"
    for(let i=0;i<reply.rawHeaders.length;i+=2)
      response += reply.rawHeaders[i]+": "+reply.rawHeaders[i+1]+"\r\n"
    socket.write(response+"\r\n")
    if(head.length) peer.write(head)
    if(tail.length) socket.write(tail)
    socket.pipe(peer).pipe(socket)
  })
  dst.end()
})
server.listen(0,host,()=>console.log("TLS_PORT",server.address().port))
input.on("close",()=>process.exit(0))
