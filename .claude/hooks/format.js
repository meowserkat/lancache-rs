// PostToolUse: format after a Rust file changes, as CI checks it.
const file = JSON.parse(require('fs').readFileSync(0, 'utf8')).tool_input?.file_path ?? '';
if (file.endsWith('.rs')) {
  const { status } = require('child_process').spawnSync('cargo', ['fmt', '--all'], {
    cwd: process.env.CLAUDE_PROJECT_DIR,
    stdio: ['ignore', 2, 2],
  });
  if (status !== 0) process.exit(2); // shows Claude why, for example a syntax error
}
