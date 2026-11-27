import { spawn, spawnSync } from 'node:child_process';
import { win32 } from 'node:path';
import { createInterface } from 'node:readline';

// Discovery-only fixture. It advertises no provider data and runs no tools.
if (process.argv[2] === '--fixture') {
  let initialized = false;
  const input = createInterface({ input: process.stdin });
  for await (const line of input) {
    let message;
    try {
      message = JSON.parse(line);
      if (message === null || typeof message !== 'object' || Array.isArray(message)) {
        throw new Error();
      }
    } catch {
      process.stderr.write('fixture_invalid_json\n');
      process.exitCode = 1;
      input.close();
      break;
    }
    const reply = { jsonrpc: '2.0', id: message.id };
    if (message.method === 'initialize') {
      reply.result = {
        protocolVersion: '2025-11-25',
        capabilities: { tools: {} },
        serverInfo: { name: 'agent-workspace-discovery-fixture', version: '0.1.0' },
      };
    } else if (message.method === 'notifications/initialized') {
      initialized = true;
      continue;
    } else if (message.method === 'tools/list' && initialized) {
      reply.result = {
        tools: [{ name: 'discovery_fixture', inputSchema: { type: 'object' } }],
      };
    } else if (message.id === undefined) {
      continue;
    } else {
      reply.error = { code: -32601, message: 'Method not supported' };
    }
    process.stdout.write(`${JSON.stringify(reply)}\n`);
  }
} else {
  if (process.platform !== 'win32') {
    process.stdout.write('{"status":"unsupported_probe_platform"}\n');
    process.exit(1);
  }

  const checkTimeout = process.argv[2] === '--check-timeout';
  const fixturePath = JSON.stringify(process.argv[1].replaceAll('\\', '/'));
  const config = `mcp_servers={quota_probe={command="node",args=[${fixturePath},"--fixture"]}}`;
  // The timeout check launches an unauthenticated stand-in with an inherited pipe.
  const command = checkTimeout
    ? '& (Get-Process -Id $PID).Path -NoProfile -NonInteractive -Command "Start-Sleep -Seconds 60"'
    : 'codex app-server --listen stdio:// -c $env:AW_MCP_PROBE_CONFIG';
  const child = spawn('pwsh', [
    '-NoProfile', '-NonInteractive', '-Command', command,
  ], {
    env: { ...process.env, AW_MCP_PROBE_CONFIG: config },
    stdio: ['pipe', 'pipe', 'ignore'],
    windowsHide: true,
  });
  let status = 'mcp_discovery_failed';
  const send = (message) => child.stdin.write(`${JSON.stringify(message)}\n`);
  const timer = setTimeout(() => {
    status = 'mcp_discovery_timeout';
    child.stdin.end();
  }, checkTimeout ? 1_000 : 20_000);
  const shutdownTimer = setTimeout(() => {
    if (child.pid && child.exitCode === null && child.signalCode === null) {
      const taskkill = win32.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'taskkill.exe');
      const killed = spawnSync(taskkill, ['/PID', String(child.pid), '/T', '/F'], {
        stdio: 'ignore', timeout: 2_000, windowsHide: true,
      });
      if (killed.status === 0) {
        status = checkTimeout ? 'timeout_cleanup_verified' : 'mcp_discovery_timeout';
      } else {
        status = 'process_tree_exit_unconfirmed';
        child.kill();
      }
    }
    input.close();
    child.stdin.destroy();
    child.stdout.destroy();
  }, checkTimeout ? 3_000 : 25_000);
  child.stdin.on('error', () => child.stdin.end());
  child.on('error', () => child.stdin.end());
  child.on('close', (code) => {
    clearTimeout(timer);
    clearTimeout(shutdownTimer);
    if (code !== 0 && status === 'mcp_discovery_succeeded') status = 'process_exit_failed';
    process.stdout.write(`${JSON.stringify({ status })}\n`);
    process.exitCode = (checkTimeout ? status === 'timeout_cleanup_verified' : status === 'mcp_discovery_succeeded') ? 0 : 1;
  });

  const input = createInterface({ input: child.stdout });
  if (!checkTimeout) {
    send({ id: 1, method: 'initialize', params: {
      clientInfo: { name: 'agent_workspace_mcp_probe', version: '0.1.0' },
    } });
  }
  try {
    for await (const line of input) {
      if (status === 'mcp_discovery_timeout') break;
      const reply = JSON.parse(line);
      if (reply.id === 1 && reply.result) {
        send({ method: 'initialized', params: {} });
        send({ id: 2, method: 'mcpServerStatus/list', params: {
          detail: 'toolsAndAuthOnly', serverName: 'quota_probe',
        } });
      } else if (reply.id === 2) {
        const fixture = reply.result?.data?.find((server) => server.name === 'quota_probe');
        if (fixture?.tools?.discovery_fixture) status = 'mcp_discovery_succeeded';
        child.stdin.end();
        break;
      } else if (reply.id === 1 && reply.error) {
        child.stdin.end();
        break;
      }
    }
  } catch {
    child.stdin.end();
  }
}
