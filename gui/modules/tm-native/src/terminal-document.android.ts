import fitAddon from '@xterm/addon-fit/lib/addon-fit.js?raw'
import xterm from '@xterm/xterm/lib/xterm.js?raw'
import css from '@xterm/xterm/css/xterm.css?raw'

export const terminalDocument = {
  html: `<!doctype html>
<html>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'">
<style>
${css}
html, body, #terminal { width: 100%; height: 100%; margin: 0; overflow: hidden; }
body { background: #000; }
#terminal { touch-action: none; }
</style>
<div id="terminal"></div>
<script>${xterm.replaceAll(/<\/script/gi, '<\\/script')}</script>
<script>${fitAddon.replaceAll(/<\/script/gi, '<\\/script')}</script>
</html>`,
}

export const startTerminal = `
const container = document.getElementById('terminal');
const term = new Terminal({
  fontFamily: 'monospace',
  scrollback: 10000,
  cursorBlink: true,
  allowProposedApi: true,
  linkHandler: { activate() {} },
});
const fit = new FitAddon.FitAddon();
const send = (event) => window.ReactNativeWebView.postMessage(JSON.stringify(event));
const ansiNames = [
  'black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white',
  'brightBlack', 'brightRed', 'brightGreen', 'brightYellow',
  'brightBlue', 'brightMagenta', 'brightCyan', 'brightWhite',
];
let configured = false;
let avoidKeyboard = true;
let lastSize;
const output = [];
function resize() {
  if (!configured) return;
  // android webview resizes the visual viewport when the keyboard overlaps it.
  container.style.height = avoidKeyboard ? window.visualViewport.height + 'px' : '';
  if (!container.clientWidth || !container.clientHeight) return;
  fit.fit();
  const size = term.cols + ':' + term.rows;
  if (size === lastSize) return;
  lastSize = size;
  send({ type: 'resize', cols: term.cols, rows: term.rows });
}
term.loadAddon(fit);
term.open(container);
term.onData((text) => {
  const bytes = new TextEncoder().encode(text);
  let data = '';
  for (const byte of bytes) data += String.fromCharCode(byte);
  send({ type: 'data', base64: btoa(data) });
});
term.onBinary((data) => send({ type: 'data', base64: btoa(data) }));
let touchY;
container.addEventListener('touchstart', (event) => {
  touchY = event.touches.length === 1 ? event.touches[0].clientY : undefined;
}, { passive: true });
container.addEventListener('touchmove', (event) => {
  if (touchY === undefined || event.touches.length !== 1) {
    touchY = undefined;
    return;
  }
  const rowHeight = term.element.clientHeight / term.rows;
  if (rowHeight <= 0) return;
  const rows = Math.trunc((touchY - event.touches[0].clientY) / rowHeight);
  if (!rows) return;
  event.preventDefault();
  touchY -= rows * rowHeight;
  term.scrollLines(rows);
}, { passive: false });
term.textarea.addEventListener('focus', () => send({ type: 'focus', focused: true }));
term.textarea.addEventListener('blur', () => send({ type: 'focus', focused: false }));
new ResizeObserver(resize).observe(container);
window.visualViewport.addEventListener('resize', resize);
document.addEventListener('message', ({ data }) => {
  const command = JSON.parse(data);
  switch (command.type) {
    case 'configure': {
      const { theme, fontSize } = command;
      avoidKeyboard = command.avoidKeyboard;
      term.options.fontSize = fontSize;
      if (theme) {
        term.options.theme = {
          background: theme.bg,
          foreground: theme.fg,
          cursor: theme.cursor,
          ...Object.fromEntries(ansiNames.map((name, index) => [name, theme.ansi[index]])),
        };
        document.body.style.backgroundColor = theme.bg;
        document.documentElement.style.colorScheme = theme.keyboard;
      }
      configured = true;
      resize();
      break;
    }
    case 'feed':
      output.push(command.base64);
      if (command.complete) {
        term.write(Uint8Array.from(atob(output.join('')), (byte) => byte.charCodeAt(0)));
        output.length = 0;
      }
      break;
    case 'focus':
      term.focus();
      break;
    case 'blur':
      term.blur();
      break;
    case 'paste':
      term.paste(command.text);
      break;
  }
});
send({ type: 'ready' });
true;`
