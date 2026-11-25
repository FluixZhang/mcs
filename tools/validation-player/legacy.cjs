'use strict'
// Internal entry point: probe validates all controller arguments before exec.
const crypto = require('node:crypto')
const protocol = require('minecraft-protocol')
const data = require('minecraft-data')
const versions = require('./versions.json')

function checkedVersion (release) {
  const canonical = versions[release]
  if (!protocol.supportedVersions.includes(canonical) ||
      data.versionsByMinecraftVersion.pc[release]?.version !== data(canonical).version.version) {
    throw new Error(`unsupported wire protocol for ${release}`)
  }
  return canonical
}

function play (port, release, username, message) {
  const version = checkedVersion(release)
  const types = data(version).protocol.play.toServer.types
  const client = protocol.createClient({ host: '127.0.0.1', port: Number(port), version,
    auth: 'offline', username, hideErrors: true, clientSettings: { viewDistance: 2 } })
  function fail (error) {
    console.error('validation-player:', String(error).slice(0, 350))
    process.exit(1)
  }
  client.on('error', fail)
  client.on('end', () => fail('server disconnected'))
  client.prependOnceListener('encryption_begin', () => fail('offline server required'))
  client.on('ping', ({ id }) => client.write('pong', { id }))
  client.on('chunk_batch_finished', () => client.write('chunk_batch_received', { chunksPerTick: 1 }))
  client.on('update_health', ({ health }) => {
    if (health <= 0) client.write('client_command', { actionId: 'perform_respawn' })
  })

  const marker = 'ready-' + crypto.randomBytes(12).toString('hex')
  let challenged = false; let ready = false; let requested = false; let sent = false
  function maybeChat () {
    if (requested && ready && !sent) {
      sent = true
      client.chat(message)
    }
  }
  client.on('position', ({ teleportId }) => {
    client.write('teleport_confirm', { teleportId })
    if (types.packet_player_loaded) client.write('player_loaded', {})
    if (!challenged) {
      challenged = true
      client.chat(`/tell ${username} ${marker}`)
    }
  })
  function acceptEcho (matches) {
    if (challenged && !ready && matches) {
      ready = true
      console.log('MCS_PLAYER_READY')
      maybeChat()
    }
  }
  // Older servers deliver the /tell as unsigned chat from our offline UUID.
  client.on('player_chat', p => acceptEcho(p.senderUuid === client.uuid && p.plainMessage === marker))
  client.on('profileless_chat', p => acceptEcho(JSON.stringify(p.message).includes(marker)))
  let pending = ''
  process.stdin.setEncoding('latin1')
  process.stdin.on('end', () => process.exit(0))
  process.stdin.on('data', chunk => {
    const lines = (pending + chunk).split('\n')
    pending = lines.pop()
    for (const line of lines) {
      const command = line.replace(/\r$/, '')
      if (command === 'quit') process.exit(0)
      if (command !== 'chat') fail('expected chat or quit')
      requested = true
      maybeChat()
    }
    if (pending.length > 5) fail('overlong stdin command')
  })
}
module.exports = { checkedVersion }
if (require.main === module) play(...process.argv.slice(2))
