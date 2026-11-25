// Image build only. minecraft-data eagerly resolves its Java data via generated
// CommonJS getters (including shared data from older releases). Keep their exact
// JSON files, not whole directories for every historical Java and Bedrock build.
const fs = require('node:fs')
const path = require('node:path')
const { checkedVersion } = require('./legacy.cjs')
for (const release of Object.keys(require('./versions.json'))) checkedVersion(release)
const root = path.join(path.dirname(require.resolve('minecraft-data')), 'minecraft-data/data')
function trim (dir) {
  for (const item of fs.readdirSync(dir, { withFileTypes: true })) {
    const file = path.join(dir, item.name)
    if (item.isDirectory()) trim(file)
    else if (!require.cache[file]) fs.unlinkSync(file)
  }
}
trim(root)
