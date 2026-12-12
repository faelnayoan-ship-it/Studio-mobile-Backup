import { loadConfig } from './config.js';
import { createGateway } from './gateway.js';
import { makeLogger } from './log.js';

const log = makeLogger();
const config = loadConfig();
const gateway = createGateway(config, { log });
const addr = await gateway.listen();
log.info('studio-mobile-mcp-server listening', { port: addr.port, stateFile: Boolean(config.stateFile) });

let stopping = false;
for (const sig of ['SIGTERM', 'SIGINT']) {
  process.on(sig, async () => {
    if (stopping) return;
    stopping = true;
    log.info('shutting down', { signal: sig });
    await gateway.close();
    process.exit(0);
  });
}
