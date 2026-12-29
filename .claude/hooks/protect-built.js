// PreToolUse: refuse hand edits to files the dashboard build generates.
const file = JSON.parse(require('fs').readFileSync(0, 'utf8')).tool_input?.file_path ?? '';
if (/(src[\\/]dashboard\.html|dashboard[\\/]THIRD-PARTY-LICENSES\.txt)$/i.test(file)) {
  console.error('This file is generated. Edit dashboard/ and run `npm run build` there instead.');
  process.exit(2);
}
