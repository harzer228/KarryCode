// Isolated server plugin host. The parent owns the sandbox and the request deadline.
import fs from 'node:fs'
import { registerHooks } from 'node:module'
import { pathToFileURL } from 'node:url'
import { resolve } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'

if (Number(process.versions.node.split('.')[0]) < 24) throw Error('Node.js 24 required')
const cwd = process.cwd()
// Windows can deny GetFinalPathNameByHandle in AppContainer when an ancestor
// cannot be listed. Rust creates the private working directory without links.
// Only this exact directory is already known, never approximate paths below it.
if (process.platform === 'win32') {
  const native = fs.realpathSync.native
  try { native(cwd) } catch (e) {
    if (!['EPERM','EACCES'].includes(e.code)) throw e
    fs.realpathSync.native = (path,options) => path === cwd
      ? (options === 'buffer' || options?.encoding === 'buffer' ? Buffer.from(cwd) : cwd)
      : native(path, options)
  }
}
process.env.CONTEXT_MODE_DATA_DIR = cwd
process.env.HOME = process.env.USERPROFILE = cwd
process.env.XDG_DATA_HOME = process.env.XDG_CONFIG_HOME = cwd
const send = (file, value) => {
  const data = JSON.stringify(value)
  if (Buffer.byteLength(data) > 1024 * 1024) throw Error('Plugin response exceeds 1 MiB')
  fs.writeFileSync(file + '.tmp', data)
  fs.renameSync(file + '.tmp', file)
}
const receive = async file => {
  while (!fs.existsSync(file)) await delay(12)
  const data = JSON.parse(fs.readFileSync(file, 'utf8'))
  fs.unlinkSync(file)
  return data
}
let sequence = 0
async function ask(params) {
  const id = ++sequence
  send('callback-' + id, {jsonrpc:'2.0', id, method:'permission.assert', params})
  const reply = await receive('decision-' + id)
  if (reply.id !== id || reply.result !== true) {
    const action = params?.action ?? params?.permission
    throw Error(action ? `KarryCode denied permission (${action})` : 'KarryCode denied permission')
  }
}

// Standalone files often import only Plugin.define or the legacy tool helper.
const shim = [
  'export const Plugin = {define: x=>x};',
  'export const tool = Object.assign(x=>x,{schema:{}});',
  'for (const type of ["string","number","boolean","integer"]) tool.schema[type]=()=>({type,describe(description){this.description=description;return this},optional(){this.optionalValue=true;return this}});'
].join('\n')
registerHooks({resolve(specifier, ctx, next) {
  if (specifier === '@opencode/plugin' || specifier === '@opencode-ai/plugin') {
    try {return next(specifier, ctx)} catch (e) {
      if (e.code !== 'ERR_MODULE_NOT_FOUND') throw e
      return {url:'data:text/javascript,' + encodeURIComponent(shim), shortCircuit:true}
    }
  }
  return next(specifier,ctx)
}})
const tools = new Map(), hooks = new Map(), listeners = new Set()
let sessionID, dispose, legacy = {}, controller
const hook = scope => async (name, fn) => {
  const key = scope + name
  if (!hooks.has(key)) hooks.set(key, [])
  hooks.get(key).push(fn)
}
async function run(key, input) {
  for (const fn of hooks.get(key) ?? []) await fn(input)
}
const events = {
  subscribe({types,signal}={}) {
    const queue=[]
    let wake
    const notify = e => { if (!types || types.includes(e.type)) {queue.push(e); wake?.()} }
    listeners.add(notify)
    signal?.addEventListener('abort',()=>{listeners.delete(notify);wake?.()},{once:true})
    return (async function*(){
      try {
        while (!signal?.aborted) {
          if (!queue.length) await new Promise(r=>{wake=r})
          if (queue.length) yield queue.shift()
        }
      } finally {listeners.delete(notify)}
    })()
  }
}
async function emit(type) {
  const data={sessionID}
  for (const sendEvent of listeners) sendEvent({type,data})
  await legacy.event?.({event:{type,properties:{...data,info:{id:sessionID}}}})
  await delay(0)
}
const add = t => {
  if (typeof t?.execute !== 'function' || tools.has(t.name)) throw Error('Invalid or duplicate server tool')
  tools.set(t.name,t)
}
const storage = new Map()
const text = data => typeof data==='string'?data:Array.isArray(data)?data.map(p=>p.text??'').join('\n'):JSON.stringify(data??'')
async function setup(p) {
  sessionID=p.sessionID
  const mod=await import(pathToFileURL(resolve('package',p.entry)).href)
  const plugin=mod.default??mod
  const project={id:'isolated',canonical:cwd,worktree:cwd}
  const ctx={
    location:{directory:cwd,worktree:cwd,project}, options:p.options??{}, app:{version:'2.6.4'},
    storage:{async get(k){return storage.get(k)},async set(k,v){storage.set(k,v)},async delete(k){return storage.delete(k)}},
    tool:{transform:async f=>f({add}),hook:hook('tool.')},session:{hook:hook('session.')},event:events,
    permission:{assert:ask}
  }
  if (typeof plugin.setup==='function') dispose=await plugin.setup(ctx)
  else {
    const init=plugin.server??(typeof plugin==='function'?plugin:Object.values(mod).find(f=>typeof f==='function'))
    if (!init) throw Error('No server setup or legacy server function. TUI plugins unsupported')
    legacy=await init({directory:cwd,worktree:cwd,project,client:{app:{log:async()=>{}}}},ctx.options)??{}
    dispose=legacy.dispose
    for (const [name,t] of Object.entries(legacy.tool??{})) {
      const properties={},required=[]
      for (const [k,v] of Object.entries(t.args??{})) {
        const prop=v.toJSONSchema?.()??{type:typeof v.type==='string'?v.type:'string',description:v.description}
        properties[k]=prop
        if (!v.optionalValue && !v.isOptional?.()) required.push(k)
      }
      add({...t,name,input:{type:'object',properties,required}})
    }
  }
  await emit('session.created')
  return [...tools.values()].map(({name,description,input})=>({name,description:description??name,schema:input??{type:'object',properties:{}}}))
}
async function dispatch(method,p,id) {
  const base={sessionID,agent:'build',id:String(p.id??id),messageID:String(id),signal:controller.signal,abort:controller.signal,ask}
  switch (method) {
    case 'setup': return setup(p)
    case 'prompt': {
      await run('session.prompt',{...base,prompt:{text:p.text}})
      await legacy['chat.message']?.(base,{parts:[{type:'text',text:p.text}]})
      break
    }
    case 'context': case 'compaction': {
      const c={...base,system:[],context:[]}
      if (method==='context') {
        await run('session.context',c)
        await run('session.generate',c)
        const extra={system:[]}
        await legacy['experimental.chat.system.transform']?.(base,extra)
        c.context.push(...extra.system)
      } else {
        await run('session.compaction',c)
        await legacy['experimental.session.compacting']?.(base,c)
      }
      return [...c.system,...c.context,c.prompt].map(t=>t?.text??t).filter(t=>typeof t==='string').join('\n')
    }
    case 'before': {
      const i={...base,...p}
      await run('tool.execute.before',i)
      const out={args:i.input}
      await legacy['tool.execute.before']?.({...base,tool:p.tool,callID:base.id},out)
      return out.args
    }
    case 'execute': {
      const t=tools.get(p.name)
      if (!t) throw Error('Tool is no longer registered')
      const result=await t.execute(p.input,{...base,callID:base.id,directory:cwd,worktree:cwd})
      return text(result?.content??result?.output??result)
    }
    case 'after': {
      const i={...base,...p,result:{content:[{type:'text',text:p.output}]},status:p.failed?'error':'success',error:{message:p.output}}
      await run('tool.execute.after',i)
      const out={output:text(i.result.content),isError:p.failed}
      await legacy['tool.execute.after']?.({...base,tool:p.tool,callID:base.id,args:p.input},out)
      return out.output
    }
    case 'event': await emit(p.type); break
    case 'shutdown': await emit('session.deleted'); if (typeof dispose==='function') await dispose(); break
    default: throw Error('Unsupported server plugin method')
  }
  return null
}
for (let id=1; ;id++) {
  const req=await receive('request-'+id)
  controller=new AbortController()
  const abort=setInterval(()=>{if(fs.existsSync('cancel-'+id)) controller.abort()},20)
  try {
    const result=await dispatch(req.method,req.params,id)
    send('response-'+id,{jsonrpc:'2.0',id,result})
  } catch(e) {
    send('response-'+id,{jsonrpc:'2.0',id,error:{code:-32000,message:String(e.message??e).slice(0,1200)}})
  } finally {clearInterval(abort)}
  if(req.method==='shutdown') break
}
