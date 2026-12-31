import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import vm from 'node:vm';

const require = createRequire(import.meta.url);
const { zhDict, enDict } = require(join(process.cwd(), 'dist', 'shared', 'i18n.js'));

let clock = 0;
let wallClock = 0;
let locale = 'zh';
let configChanged;
let actionReceived;
let idleCheckReceived;
let typingCheerReceived;
let clipboardReceived;
let fileHoverReceived;
let perchEdgeReceived;
let careReceived;
let fileDropReceived;
const inboxDrops = [];
const karinaMessages = [];
let smartBatch = { generated_at: null, lines: [] };
let museChatOpens = 0;
let karinaDrops = 0;
const weatherHoldCalls = [];
let updateState;
let frame;
let lastDraw;
/** Patches the pet window wrote back, in order (reminder bookkeeping). */
const configPatches = [];
/** What the pet window believes the config is, kept in step with the patches. */
let currentConfig = {};
/** Local day key of a timestamp, mirroring src/renderer/lite-day.ts. */
const dayKeyOf = (time) => {
  const date = new Date(time);
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
};
/** What the (stubbed) backend answers for `system_load`. */
let loadState = { available: false, cpu: null, memory: null, batteryPercent: null, charging: false };
/** Every drawImage the pet window issued, so a single frame can be asserted on. */
const drawHistory = [];
const transforms = [];
const intervals = [];
const moves = [];
/** Frames the pet asked for, and the delays it armed — the idle-loop contract. */
let framesRequested = 0;
const timeoutDelays = [];
const timeoutCallbacks = [];
const canvasEvents = new Map();
const windowEvents = new Map();
/** Every pixel the pet window looked up while hit-testing, in backing-store px. */
const hitSamples = [];
let speechCount = 0;
const speech = { hidden: true, style: {}, get textContent() { return this.line || ''; }, set textContent(value) { this.line = value; speechCount++; } };
const hearts = { hidden: true, style: {}, offsetWidth: 20 };
const affinityChip = { hidden: true, style: {}, textContent: '' };
const dream = { hidden: true, style: {}, textContent: '' };
const sign = { hidden: true, style: {}, textContent: '' };
const mood = { hidden: true, style: {}, textContent: '' };
class FakeDate extends Date {
  constructor(value = wallClock) { super(value); }
  static now() { return wallClock; }
}
const clipRects = [];
const drawing = {
  clearRect() {}, save() {}, restore() {}, translate() {}, scale(...args) { transforms.push(args); },
  rect(...args) { clipRects.push(args); }, clip() {},
  drawImage(...args) { lastDraw = args; drawHistory.push(args); },
  getImageData: (x, y) => { hitSamples.push([x, y]); return { data: [0, 0, 0, 255] }; },
  // The care props: the tray bubbles, the falling treat and the wand. None of
  // them is asserted through the canvas, so the stubs only have to not throw.
  beginPath() {}, moveTo() {}, quadraticCurveTo() {}, arc() {}, ellipse() {},
  fill() {}, stroke() {}, rotate() {}, fillText() {},
};
const canvas = {
  style: {}, getContext: () => drawing,
  addEventListener: (name, callback) => canvasEvents.set(name, callback),
};
let weatherClears = 0;
const weatherDrawing = {
  ...drawing,
  clearRect() { weatherClears++; },
  fillRect() {}, closePath() {}, lineTo() {}, stroke() {},
  createRadialGradient: () => ({ addColorStop() {} }),
};
const weatherCanvas = { style: {}, width: 0, height: 0, getContext: () => weatherDrawing };
const api = {
  getConfig: async () => ({ ...currentConfig }),
  getI18n: async () => ({ locale, dict: locale === 'en' ? enDict : zhDict }),
  // Any broadcast — from a patch or from the test — records what the pet will
  // believe, exactly like the real `config-changed` event does.
  onConfigChanged: callback => {
    configChanged = (cfg) => { currentConfig = { ...cfg }; callback(cfg); };
  },
  onPetAction: callback => { actionReceived = callback; },
  onPetCare: callback => { careReceived = callback; },
  onFileDrop: callback => { fileDropReceived = callback; return () => {}; },
  // Karina's inbox relay: dropped files are handed over, messages she left
  // are announced once; openMuseChat is only for the clipboard bubble click.
  karinaInboxDrop: async (paths) => { inboxDrops.push(paths); return { copied: paths.length, skipped: 0, names: paths }; },
  karinaMessagesPoll: async () => karinaMessages.splice(0),
  karinaSmartLines: async () => smartBatch,
  openMuseChat: () => { museChatOpens++; },
  karinaWeather: async () => ({ condition: 'rain', temp_c: 20 }),
  karinaWeatherActive: active => { weatherHoldCalls.push(active); },
  onIdleCheck: callback => { idleCheckReceived = callback; },
  onPerchEdge: callback => { perchEdgeReceived = callback; },
  onKarinaShadow: () => {},
  onFileDragHover: callback => { fileHoverReceived = callback; },
  onTypingCheer: callback => { typingCheerReceived = callback; },
  onWakeGreeting: () => {},
  onClipboardLong: callback => { clipboardReceived = callback; },
  petList: async () => ({ pets: [{
    id: 'karina', url: 'data:image/png;base64,AA',
    manifest: {
      sprite: { frameWidth: 100, frameHeight: 100, columns: 4, scale: 1 },
      animations: {
        idle: { frames: [0], fps: 2 }, click: { frames: [1], fps: 2 },
        wave: { frames: [2], fps: 2 }, yawn: { frames: [3], fps: 2 },
        stretch: { frames: [4], fps: 2 }, scratch: { frames: [5], fps: 2 },
        sleep: { frames: [6], fps: 2 }, walk: { frames: [7], fps: 2 },
        held: { frames: [8], fps: 2 },
        'perch-top': { frames: [9], fps: 2, anchorX: 0.5, anchorY: 0.61 },
        'perch-bottom': { frames: [10], fps: 2, anchorX: 0.5, anchorY: 0.78 },
        'perch-side': { frames: [11], fps: 2, anchorX: 0.4, anchorY: 0.53 },
      },
    },
  }] }),
  setClickThrough() {}, autoMoveStop() {}, autoMoveStart() {},
  dragBegin() {}, dragMove() {}, dragEnd() {}, karinaDrop() { karinaDrops++; },
  getWindowPosition: async () => [100, 100],
  getWindowCenterTarget: async () => [810, 294],
  moveWindowTo: async (x, y) => { moves.push([x, y]); },
  windowEdgeGaps: async () => null,
  // The bounce box Rust would compute: the pet lives inside 0..1920 × 0..1040 with
  // a 300 px window whose visible box is inset by (100, 170).
  flightBounds: async () => ({ ok: true, minX: -100, minY: -170, maxX: 1720, maxY: 750 }),
  getSystemLoad: async () => loadState,
  // Mirrors the real backend: the patch is merged, persisted and broadcast back,
  // which is what makes the daily counters accumulate across batches.
  setConfig: async (patch) => {
    configPatches.push(patch);
    currentConfig = { ...currentConfig, ...patch };
    queueMicrotask(() => configChanged?.({ ...currentConfig }));
    return currentConfig;
  },
  updateCheck: async () => ({ status: 'available', currentVersion: '0.6.5', version: '0.6.6',
    autoCheck: true, autoDownload: true, channel: 'stable' }),
  updateDownload: async () => ({ status: 'downloaded', currentVersion: '0.6.5', version: '0.6.6',
    autoCheck: true, autoDownload: true, channel: 'stable' }),
  onUpdateState: callback => { updateState = callback; },
};
const browser = {
  // A non-1 ratio on purpose: the canvas backing store is 300*dpr while every
  // hit test is fed CSS coordinates, and mixing the two broke dragging and the
  // right-click menu on any scaled display.
  api, devicePixelRatio: 2,
  setInterval: callback => { intervals.push(callback); return intervals.length; },
  setTimeout: (callback, delay) => {
    timeoutDelays.push(delay);
    timeoutCallbacks.push({ callback, delay });
    if (delay === 32) { clock += 125; queueMicrotask(callback); }
    return 1;
  },
  clearTimeout() {}, addEventListener: (name, callback) => windowEvents.set(name, callback),
};
const context = {
  window: browser, document: {
    hidden: false,
    addEventListener() {},
    body: { style: {} },
    documentElement: {},
    querySelectorAll: () => [],
    getElementById: id => ({
      'pet-canvas': canvas, 'pet-weather': weatherCanvas, 'pet-speech': speech, 'pet-hearts': hearts, 'pet-dream': dream,
      'pet-sign': sign, 'pet-mood': mood,
      'pet-affinity': affinityChip,
    })[id],
  },
  Image: class {
    complete = true;
    set src(url) {
      this._src = url;
      this.naturalWidth = (url.endsWith('bulu.png') ? 4 : url.includes('airborne') ? 8 : 16) * 192;
      this.naturalHeight = this.naturalWidth;
      if (this.onload) queueMicrotask(() => this.onload());
    }
  },
  performance: { now: () => clock }, Date: FakeDate,
  requestAnimationFrame(callback) { framesRequested++; frame = callback; },
  queueMicrotask, Math, Number, Promise, console,
};
vm.createContext(context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-i18n.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-image.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-day.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-affinity.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-achievements.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-care.js'), 'utf8'), context);
// The gait owns the walking frame, the body bob and the glide speed, and the
// pack model owns how an imported character is drawn — the pet loop calls into
// both, so they load in the same order index.html loads them.
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-gait.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-pack.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-throw.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-file-reaction.js'), 'utf8'), context);
// The pet loop's two pure helpers: the chime's next hour / reminder bounds and
// the sticker outline it stamps from a cutout.
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-pet-timing.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-pet-outline.js'), 'utf8'), context);
vm.runInContext(readFileSync(join(process.cwd(), 'dist/renderer/lite-app.js'), 'utf8'), context);
await new Promise(resolve => setImmediate(resolve));
/** The boot-time startup-weather attempt, saved for the blocked-then-plays test. */
const startupWeatherCallback = timeoutCallbacks.find(t => t.delay === 6000)?.callback;
assert.ok(startupWeatherCallback, 'startup weather should be scheduled at boot');

// The first drawn frame is the resting state: it comes from the base sheet's idle
// row (192 px cells, row 0) and is a still pose.
frame(clock += 16);
assert.ok(drawHistory.some(args => args[3] === 192 && args[2] === 0),
  'the idle state should draw the base sheet idle row');

// The resting pose blinks: the sheet's fourth idle cell is the closed-eye frame
// scripts/build-bulu-blink.mjs bakes in, and it has to appear every few seconds
// without turning the pet into a metronome.
drawHistory.length = 0;
for (let i = 0; i < 750; i++) frame(clock += 16);
const idleFrames = drawHistory.filter(args => args[2] === 0);
const blinkFrames = idleFrames.filter(args => args[1] === 3 * 192);
assert.ok(blinkFrames.length > 0, 'the resting pet should blink every few seconds');
assert.ok(blinkFrames.length < idleFrames.length / 4,
  `blinking must stay occasional, got ${blinkFrames.length}/${idleFrames.length} frames`);
for (const column of [1, 2]) {
  assert.ok(idleFrames.some(args => args[1] === column * 192), 'a blink has intermediate eyelids');
}

// A frame is only asked for while something is actually moving. The loop re-armed
// itself unconditionally before this, which repainted the canvas 60 times a second
// for as long as the app ran — including the hours the pet spends standing still,
// where nothing changes between two blinks. That is the one thing a desktop pet
// advertising "lightweight" cannot do.
framesRequested = 0;
timeoutDelays.length = 0;
frame(clock += 16);
assert.equal(framesRequested, 0, 'an idle pet must not ask for another frame');
assert.ok(timeoutDelays.at(-1) <= 1000,
  `the sleeping loop must arm its own backstop, armed ${timeoutDelays.at(-1)} ms`);

// A touch wakes it. The long press is noticed from a frame and the tap answer is
// drawn, so a press cannot wait for the backstop to come around.
framesRequested = 0;
canvasEvents.get('mousedown')({ button: 0, offsetX: 120, offsetY: 175, screenX: 100, screenY: 100 });
assert.ok(framesRequested > 0, 'pressing the pet must wake the sleeping loop');
windowEvents.get('mouseup')();
frame(clock += 20);

// …and a pet that is walking does keep drawing, or the gait would freeze mid-stride.
configChanged({ skin: 'bulu', petScale: 1, opacity: 1, autoMove: true, locale: 'zh' });
clock += 6000; // past nextWalk: the pet decides to go for a walk
frame(clock);
for (let i = 0; i < 3; i++) {
  framesRequested = 0;
  frame(clock += 16);
  assert.ok(framesRequested > 0, 'a walking pet must keep asking for frames');
}

// Walking back to rest hands the loop back to the idle path.
configChanged({ skin: 'bulu', petScale: 1, opacity: 1, autoMove: false, locale: 'zh' });
frame(clock += 4000); // the walk has run out: stopWalking()
framesRequested = 0;
frame(clock += 16);
assert.equal(framesRequested, 0, 'the pet stands still again once the walk is over');

for (const x of [110, 135, 115, 140]) {
  clock += 50;
  canvasEvents.get('mousemove')({ offsetX: x, offsetY: 175, buttons: 0 });
}
// The stock line, or one of Karina's own lines (Jay / GD / aespa jokes).
assert.match(speech.textContent, /好舒服呀～|Jay|GD|BIGBANG|aespa|柳智敏|鼠标|摸|晴天/);
assert.equal(hearts.hidden, false);

// Regression: the pet is click-through unless the hit test finds its pixels. The
// backing store is 300*dpr while the hit test receives CSS coordinates, so the
// lookup has to be scaled — otherwise dragging and the right-click menu die on
// every display that is not at 100%.
assert.ok(hitSamples.length > 0, 'moving the pointer should hit-test the pet');
assert.ok(hitSamples.some(([x, y]) => x === 140 * 2 && y === 175 * 2),
  `hit test must read device pixels, got ${JSON.stringify(hitSamples.slice(0, 4))}`);

// Switching config.locale must swap the dictionary the pet speaks from.
clock += 3300; // clear the petting cooldown
locale = 'en';
configChanged({ skin: 'cat', petScale: 1, opacity: 1, autoMove: false, locale: 'en',
  standReminderEnabled: true, standReminderMinutes: 5, hourlyChime: true });
await new Promise(resolve => setImmediate(resolve));
for (const x of [110, 135, 115, 140]) {
  clock += 50;
  canvasEvents.get('mousemove')({ offsetX: x, offsetY: 175, buttons: 0 });
}
assert.equal(speech.textContent, 'That feels nice~');
locale = 'zh';
configChanged({ skin: 'cat', petScale: 1, opacity: 1, autoMove: false, locale: 'zh',
  standReminderEnabled: true, standReminderMinutes: 5, hourlyChime: true });
await new Promise(resolve => setImmediate(resolve));
assert.equal(context.liteCurrentLocale(), 'zh');

// ---------- part-aware interaction ----------
// One tap answers from the region it landed on, a quick second tap is read as
// affection, and a hold that never becomes a drag makes the pet ask for mercy.
const config = (extra = {}) => {
  currentConfig = {
    skin: 'bulu', petScale: 1, opacity: 1, autoMove: false, locale: 'zh',
    standReminderEnabled: true, standReminderMinutes: 5, hourlyChime: true,
    fileDropReactions: true, ...extra,
  };
  configChanged(currentConfig);
};
const tap = (x, y) => {
  canvasEvents.get('mousedown')({ button: 0, offsetX: x, offsetY: y, screenX: 100, screenY: 100 });
  canvasEvents.get('mousemove')({ offsetX: x, offsetY: y, screenX: 100, screenY: 100, buttons: 0 });
};
config();
clock += 400; // clear the petting cooldown and the double-tap window
tap(120, 175);
assert.equal(speech.textContent, '喵？叫我干嘛～', 'a tap on the head should answer as the head');
clock += 400;
tap(120, 270);
assert.equal(speech.textContent, '痒痒的，别戳啦～', 'a tap on the body should answer as the body');

clock += 400;
tap(120, 175);
clock += 100;
tap(120, 175);
assert.match(speech.textContent, /嘿嘿，我也喜欢你！|Jay|GD|BIGBANG|aespa|柳智敏|鼠标|摸|晴天/,
  'two quick taps should be read as affection');
assert.equal(museChatOpens, 0, 'a double tap must not open the Muse chat');
assert.equal(hearts.hidden, false, 'a double tap should show hearts');
assert.equal(browser.__boolooLiteState().action, 'wave', 'a double tap should wave');
frame(clock += 2600);

canvasEvents.get('mousedown')({ button: 0, offsetX: 120, offsetY: 175, screenX: 100, screenY: 100 });
frame(clock += 800);
assert.equal(speech.textContent, '摸够了吗…爪子都麻了', 'holding the pet should make it complain');
assert.equal(browser.__boolooLiteState().action, 'scratch', 'the hold reaction is the fifth pose row');
windowEvents.get('mouseup')();
assert.equal(browser.__boolooLiteState().action, 'scratch', 'release must not cancel a hold with a tap');
frame(clock += 2600);

// Stroking the back is a different gesture from stroking the head: the pet
// settles down and grooms itself instead of just melting.
clock += 400;
for (const x of [110, 135, 115, 140]) {
  clock += 50;
  canvasEvents.get('mousemove')({ offsetX: x, offsetY: 270, buttons: 0 });
}
assert.match(speech.textContent, /呼噜噜……背上也舒服～|Jay|GD|BIGBANG|aespa|柳智敏|鼠标|摸|晴天/,
  'stroking the back should purr');
assert.equal(browser.__boolooLiteState().action, 'groom', 'a stroked back makes the pet groom');
frame(clock += 2600);

wallClock = 300_001;
intervals[0]();
await new Promise(resolve => setImmediate(resolve));
assert.ok(moves.length > 2, 'standing reminder should move through intermediate positions');
assert.deepEqual(moves.at(-1), [810, 294]);
assert.equal(speech.textContent, '老板，该站起来活动活动了！');

configChanged({ skin: 'cat', petScale: 1, opacity: 1, autoMove: false,
  standReminderEnabled: true, standReminderMinutes: 7 });
const beforeCustom = moves.length;
wallClock += 6 * 60_000;
intervals[0]();
assert.equal(moves.length, beforeCustom, 'custom interval must wait the full duration');
wallClock += 60_001;
intervals[0]();
await new Promise(resolve => setImmediate(resolve));
assert.ok(moves.length > beforeCustom, 'custom interval should trigger a new reminder');

configChanged({ skin: 'cat', petScale: 1, opacity: 1, autoMove: false,
  standReminderEnabled: false, standReminderMinutes: 5 });
const moveCount = moves.length;
wallClock += 1_000_000;
intervals[0]();
assert.equal(moves.length, moveCount, 'disabled reminders should not move the pet');

speech.hidden = true;
frame(clock += 91_000);
assert.equal(dream.hidden, true, 'dream should wait until the pet settles to sleep');
assert.deepEqual(lastDraw.slice(1, 3), [0, 384], 'sleep starts with open eyes');
frame(clock += 150);
assert.equal(lastDraw[1], 192, 'sleeping eyes start to close');
frame(clock += 1300);
assert.equal(lastDraw[1], 576, 'stay asleep instead of looping through open eyes');
assert.equal(dream.hidden, false, 'sleeping pet should display a dream bubble');
assert.ok(dream.textContent, 'dream bubble should contain an icon');
canvasEvents.get('mousedown')({ button: 0, offsetX: 120, offsetY: 175, screenX: 100, screenY: 100 });
canvasEvents.get('mousemove')({ offsetX: 120, offsetY: 175, screenX: 100, screenY: 100, buttons: 0 });
frame(clock += 20);
assert.equal(dream.hidden, true, 'interaction should dismiss the dream bubble');

wallClock = 3_600_050;
intervals[0]();
// In a UTC test run this lands at 01:00, where the sleep nudge shares the
// tick and wins the bubble; either line proves the hour was announced.
assert.match(speech.textContent,
  new RegExp(`^现在是 ${new Date(wallClock).getHours()} 点啦～$|^${new Date(wallClock).getHours()} 点|都这个点了`),
  'the hourly chime announces the hour (stock or Karina line)');
const chimed = speechCount;
wallClock += 10_000;
intervals[0]();
assert.equal(speechCount, chimed, 'hourly announcement should happen once');
configChanged({ skin: 'cat', petScale: 1, opacity: 1, autoMove: false,
  standReminderEnabled: false, standReminderMinutes: 5, hourlyChime: false });
wallClock = 7_200_050;
intervals[0]();
assert.equal(speechCount, chimed, 'disabled hourly announcement should stay silent');
configChanged({ skin: 'cat', petScale: 1, opacity: 1, autoMove: false,
  standReminderEnabled: false, standReminderMinutes: 5, hourlyChime: true });
wallClock = 10_900_000;
intervals[0]();
assert.equal(speechCount, chimed, 'a missed hour after suspension should not announce late');

configChanged({ skin: 'bulu', petScale: 1, opacity: 1, autoMove: false,
  standReminderEnabled: false, standReminderMinutes: 5, hourlyChime: false });

// Dropping a file on the pet hands it to Karina's inbox, and a message she
// left there is announced on the next poll — once.
fileDropReceived({ paths: ['C:\\Users\\yunny\\Desktop\\报告.pdf'], position: { x: 300, y: 350 } });
await new Promise(resolve => setImmediate(resolve));
assert.deepEqual(inboxDrops, [['C:\\Users\\yunny\\Desktop\\报告.pdf']],
  'a dropped file should be copied to the Karina inbox');
karinaMessages.push({ id: 'm1', text: 'aespa 出新视频啦' });
wallClock += 21_000;
intervals[0]();
await new Promise(resolve => setImmediate(resolve));
assert.equal(speech.textContent, 'aespa 出新视频啦', 'a Karina message should be announced');
wallClock += 21_000;
intervals[0]();
await new Promise(resolve => setImmediate(resolve));
assert.equal(speech.textContent, 'aespa 出新视频啦', 'and not announced twice');

actionReceived('wave');
frame(clock += 100);
assert.equal(lastDraw[3], 192, 'Bulu actions should use the dedicated action cell size');
frame(clock += 600);
// Each action loads its own sheet. Wave is already on its second row.
assert.match(lastDraw[0]._src, /bulu-wave/);
assert.deepEqual(lastDraw.slice(1,3), [192, 192], 'wave advances to frame 17');
actionReceived('groom');
frame(clock += 1100);
assert.match(lastDraw[0]._src, /bulu-groom/);
actionReceived('scratch');
frame(clock += 1100);
assert.match(lastDraw[0]._src, /bulu-scratch/);
actionReceived('unknown');
assert.equal(browser.__boolooLiteState().action, 'scratch', 'unknown actions should be ignored');
frame(clock += 2600);
assert.equal(browser.__boolooLiteState().action, null, 'action should return to normal playback');

canvasEvents.get('mousedown')({ button: 0, offsetX: 120, offsetY: 175, screenX: 100, screenY: 100 });
canvasEvents.get('mousemove')({ offsetX: 140, offsetY: 175, screenX: 126, screenY: 100, buttons: 1 });
transforms.length = 0;
frame(clock += 125);
assert.match(lastDraw[0]._src, /bulu-airborne/, 'carried cats should brace instead of walking');
frame(clock += 110);
assert.deepEqual(lastDraw.slice(1,3), [0, 0]);
assert.equal(transforms.some(([x]) => x < 0), true, 'dragging right should mirror the left-facing walking art');
canvasEvents.get('mousemove')({ offsetX: 110, offsetY: 175, screenX: 96, screenY: 100, buttons: 1 });
transforms.length = 0;
frame(clock += 125);
assert.equal(transforms.some(([x]) => x < 0), false, 'dragging left should show the original walking art');
windowEvents.get('mouseup')();
canvasEvents.get('mousedown')({ button: 0, offsetX: 120, offsetY: 175, screenX: 100, screenY: 100 });
canvasEvents.get('mousemove')({ offsetX: 140, offsetY: 175, screenX: 126, screenY: 100, buttons: 1 });
transforms.length = 0;
frame(clock += 125);
assert.equal(transforms.some(([x]) => x < 0), true, 'the first rightward drag move must reset a previous left facing');

// An update is announced once per status change; the per-chunk download progress
// events must not re-trigger the bubble.
const update = (status, extra = {}) => updateState({ status, currentVersion: '0.6.5',
  autoCheck: true, autoDownload: true, channel: 'stable', ...extra });
windowEvents.get('mouseup')(); // not dragging: the announce gate is open
clock += 7000; // the Karina message bubble (higher priority) has expired
update('available', { version: '0.9.0', autoDownload: false });
assert.equal(speech.textContent, '✨ 发现新版本 v0.9.0，去设置里就能下载～');
const announced = speechCount;
update('downloading', { version: '0.9.0', progress: { percent: 12, transferred: 1, total: 10, bytesPerSecond: 0 } });
update('downloading', { version: '0.9.0', progress: { percent: 64, transferred: 6, total: 10, bytesPerSecond: 0 } });
assert.equal(speechCount, announced, 'download progress must not repeat the bubble');
update('downloaded', { version: '0.9.0' });
assert.equal(speech.textContent, '✅ v0.9.0 已下载完成，重启后生效');

// ---------- the user's own reminders ----------
// A due reminder is taken out of the config and held up on the sign; one that
// came due while the machine was asleep is dropped without a word.
const tick = () => new Promise(resolve => setImmediate(resolve));
const quiet = { standReminderEnabled: false, hourlyChime: false };
// The drag test above left the pointer down; a pet being dragged is not free to
// walk over with a reminder until it is let go.
windowEvents.get('mouseup')();
config({ ...quiet, reminders: [{ id: 'r-due', text: '交周报', at: wallClock - 1000 }] });
intervals[0]();
await tick();
await tick();
assert.equal(sign.hidden, false, 'a due reminder should raise the sign');
assert.equal(sign.textContent, '⏰ 交周报');
// The counter batches land whenever they land, so look at the reminder patch
// itself rather than at whatever was written last.
assert.deepEqual(configPatches.filter(patch => patch.reminders).at(-1).reminders, [],
  'a fired reminder leaves the config');

frame(clock += 16);
tap(150, 175);
assert.equal(sign.hidden, true, 'touching the pet acknowledges the reminder');

config({ ...quiet, reminders: [{ id: 'r-stale', text: '昨天的蛋糕', at: wallClock - 3 * 60 * 60_000 }] });
intervals[0]();
await tick();
assert.deepEqual(configPatches.filter(patch => patch.reminders).at(-1).reminders, [],
  'a reminder missed by hours is dropped');
assert.equal(sign.hidden, true, 'a stale reminder is never announced');

// ---------- load awareness ----------
// One hot reading is noise; two in a row make the pet sweat. A nearly empty
// battery brings the badge and a nudge, and the charger wakes it up.
loadState = { available: true, cpu: 96, memory: 72, batteryPercent: 90, charging: true };
clock += 5000;
intervals[0]();
await tick();
clock += 5000;
intervals[0]();
await tick();
frame(clock += 16);
assert.equal(mood.textContent, '💦', 'a pinned CPU should make the pet sweat');
assert.equal(mood.hidden, false, 'the sweat badge stays on screen while it is hot');
assert.equal(speech.textContent, '有点热…我歇一会儿');

loadState = { available: true, cpu: 10, memory: 40, batteryPercent: 12, charging: false };
clock += 5000;
intervals[0]();
await tick();
frame(clock += 16);
assert.equal(mood.textContent, '🪫', 'a low battery should switch the badge');
assert.equal(speech.textContent, '电量不多了，记得插电哦');

loadState = { available: true, cpu: 10, memory: 40, batteryPercent: 25, charging: true };
clock += 5000;
intervals[0]();
await tick();
frame(clock += 16);
assert.equal(mood.textContent, '⚡', 'plugging in should show the power badge');
assert.equal(speech.textContent, '来电啦！精神了 ⚡');

// A platform that cannot answer leaves the pet alone instead of guessing.
loadState = { available: false, cpu: null, memory: null, batteryPercent: null, charging: false };
clock += 5000;
intervals[0]();
await tick();
frame(clock += 16);
assert.equal(mood.textContent, '⚡', 'an unavailable reading must not clear the last badge on its own');

// ---------- daily counters behind the click heatmap ----------
// Taps are batched and merged into the config, so the settings panel's heatmap
// reads one growing bucket per local day.
config({ ...quiet });
const todayKey = dayKeyOf(wallClock);
clock += 400;
tap(120, 175);
clock += 6000; // past the 5 s batch window
intervals[0]();
await tick();
assert.equal(configPatches.at(-1).dailyStats?.[todayKey]?.clicks, 1,
  'a tap should be counted for today');
clock += 400;
tap(120, 175);
clock += 6000;
intervals[0]();
await tick();
assert.equal(configPatches.at(-1).dailyStats?.[todayKey]?.clicks, 2,
  'later taps add to the same day rather than replacing it');

// ---------- health plan ----------
// The standing reminder the pet already had, plus the look-away and water
// nudges: each keeps its own countdown and each counts towards today.
config({ ...quiet, standReminderEnabled: true, standReminderMinutes: 5 });
wallClock += 5 * 60_000 + 1000;
intervals[0]();
await tick();
await tick();
intervals[0]();
await tick();
assert.equal(configPatches.at(-1).dailyStats?.[todayKey]?.stand, 1,
  'standing up counts towards today');

config({ ...quiet, eyeRestEnabled: true, eyeRestMinutes: 20, waterEnabled: true, waterMinutes: 45 });
const beforeHealth = configPatches.length;
wallClock += 5 * 60_000;
intervals[0]();
assert.equal(configPatches.length, beforeHealth, 'the look-away nudge waits its full interval');
wallClock += 15 * 60_000 + 1000;
intervals[0]();
await tick();
assert.match(speech.textContent, /看会儿远处/, 'the look-away nudge should speak up');
intervals[0]();
await tick();
assert.equal(configPatches.at(-1).dailyStats?.[todayKey]?.eye, 1,
  'a delivered look-away nudge is counted');

wallClock += 25 * 60_000;
intervals[0]();
await tick();
assert.match(speech.textContent, /喝口水/, 'the water nudge should speak up');
intervals[0]();
await tick();
assert.equal(configPatches.at(-1).dailyStats?.[todayKey]?.water, 1,
  'a delivered water nudge is counted');

// Turning an item off means it never fires again, whatever the interval.
config({ ...quiet, eyeRestEnabled: false, eyeRestMinutes: 20, waterEnabled: false, waterMinutes: 45 });
speech.textContent = '';
const afterDisable = configPatches.length;
wallClock += 2 * 60 * 60_000;
intervals[0]();
await tick();
assert.equal(configPatches.length, afterDisable, 'disabled habits count nothing');
assert.equal(speech.textContent, '', 'disabled habits stay quiet');

// A custom interval — anything from 1 to 240 minutes, not just the presets the
// settings panel offers — is what actually drives the timer.
config({ ...quiet, eyeRestEnabled: true, eyeRestMinutes: 7 });
speech.textContent = '';
wallClock += 7 * 60_000 + 1000;
intervals[0]();
await tick();
assert.match(speech.textContent, /看会儿远处/, 'a custom look-away interval fires on its own schedule');

// ---------- affinity ----------
// Points come from touching the pet, the first hello of a day is worth extra,
// and one day is capped so the score cannot be ground out in an evening. The
// pet's running total is only ever raised, so these assertions are written as
// deltas against a total the test pins first.
config({ ...quiet, affinity: 190, statsDays: [], statsClicks: 0, statsFirstSeen: '' });
// Flush anything the earlier blocks left buffered, so this one starts from a
// known state: the pet's "already said hello today?" set is empty again.
clock += 6000;
intervals[0]();
await tick();
const clicksBefore = configPatches.filter(patch => patch.statsClicks !== undefined).at(-1).statsClicks;
speech.textContent = '';
for (let click = 0; click < 5; click++) {
  clock += 400; // keep the taps apart so they are not read as a double tap
  tap(120, 175);
}
clock += 6000;
intervals[0]();
await tick();
const afterLevelUp = configPatches.filter(patch => patch.affinity).at(-1);
assert.equal(afterLevelUp.affinity, 200,
  'five taps plus the first-hello bonus move the score from 190 to 200');
assert.match(speech.textContent, /好感度升级：Lv\.3 友好/, 'crossing a level says so');
assert.equal(afterLevelUp.statsClicks, clicksBefore + 5, 'the lifetime click count follows the taps');
assert.equal(afterLevelUp.affinityHistory.at(-1).value, 200, 'the growth history records the day');
assert.equal(afterLevelUp.statsDays.length, 1, 'and today counts as a day together');
assert.equal(afterLevelUp.statsFirstSeen.length, 10, 'the first day is remembered');
assert.equal(affinityChip.textContent, '+1 ❤️', 'every gain shows the little floating chip');
assert.equal(affinityChip.hidden, false, 'and it is on screen');

// Every further tap is worth one, until the day's 40 points are used up.
for (let click = 0; click < 4; click++) {
  clock += 400;
  tap(120, 175);
}
clock += 6000;
intervals[0]();
await tick();
const capped = configPatches.filter(patch => patch.affinity).at(-1);
assert.equal(capped.affinity, 204, 'four more taps are worth four points');

// Striking the pet is worth more than poking it.
clock += 4000;
for (const x of [110, 135, 115, 140]) {
  clock += 50;
  canvasEvents.get('mousemove')({ offsetX: x, offsetY: 270, buttons: 0 });
}
clock += 6000;
intervals[0]();
await tick();
assert.equal(configPatches.filter(patch => patch.affinity).at(-1).affinity, 207,
  'stroking the back is worth three');

// The cap holds even when the clicks keep coming: 45 taps in one day are worth
// 40 points and no more. `statsDays` already lists today, so no hello bonus.
const beforeCap = configPatches.filter(patch => patch.affinity).at(-1).affinity;
config({ ...quiet, affinity: 0, statsDays: [dayKeyOf(wallClock)], statsClicks: 0 });
for (let click = 0; click < 45; click++) {
  clock += 400;
  tap(120, 175);
}
clock += 6000;
intervals[0]();
await tick();
assert.equal(configPatches.filter(patch => patch.affinity).at(-1).affinity, beforeCap + 40,
  'one day stops at 40 points, however many taps arrive');

// ---------- feeding and the cat teaser ----------
// Hunger is the pet's own counter: it drifts up while the app runs, a treat takes
// it back down, and the tray is clicked where it is drawn. The wand pays
// affection per catch, and it must never capture the cursor on the way.
const careState = () => browser.__boolooLiteState().care;
const careHunger = () => browser.__boolooLiteState().hunger;
/** A left press, with the `preventDefault` the tray click handler calls. */
const careDown = (x, y) => canvasEvents.get('mousedown')({
  button: 0, offsetX: x, offsetY: y, screenX: 100, screenY: 100, preventDefault() {},
});
config({ ...quiet, dailyStats: {}, statsDays: [dayKeyOf(wallClock)], statsClicks: 0 });
windowEvents.get('mouseup')();
frame(clock += 16);

// Six hours of company: the meter fills up and the pet says so.
const hungerStart = careHunger();
clock += 6 * 60 * 60_000;
frame(clock);
assert.equal(careHunger(), 100, 'a long stretch between meals fills the hunger meter');
assert.ok(careHunger() > hungerStart, 'and it can only climb');
clock += 21_000; // let the nap the long stretch caused end: hunger defers while asleep
frame(clock);
wallClock += 1000;
intervals[0]();
assert.equal(speech.textContent, '饿扁了…有吃的吗？', 'a starving pet asks for food');

// Right-click → 喂食… opens the tray above the pet's head.
careReceived('tray');
frame(clock += 16);
assert.equal(careState(), 'tray');
assert.equal(speech.textContent, '点一个喂给我吧～');
assert.equal(browser.__boolooHitTest(150, 48), true, 'the treat bubbles are clickable');

// Clicking the can eats it: 45 points off, the meal plays out, and the treat is
// paid for in affection once the chewing ends.
const affinityBeforeMeal = browser.__boolooLiteState().affinity;
careDown(150, 48);
assert.equal(careState(), 'eating', 'the click on the can starts a meal');
assert.equal(careHunger(), 55, 'the can takes 45 points off a full meter');
canvasEvents.get('mousemove')({ button: 0, offsetX: 150, offsetY: 48, screenX: 100, screenY: 100, buttons: 0 });
windowEvents.get('mouseup')();
clock += 6000;
intervals[0]();
await tick();
assert.equal(configPatches.filter(patch => patch.petStats).at(-1).petStats.hunger, 55,
  'the hunger the pet drifted and the meal changed is written back to the config');
assert.equal(configPatches.filter(patch => patch.petStats).at(-1).petStats.mood, 78,
  'a can is also worth eight points of mood');
frame(clock += 2500);
assert.equal(careState(), null, 'the meal is over');
assert.equal(browser.__boolooLiteState().affinity, affinityBeforeMeal + 2, 'the can is worth two points');
assert.equal(hearts.hidden, false, 'a finished meal makes the pet happy');
assert.equal(speech.textContent, '罐头！今天是大餐 🥫');

// Settings feeds through the same relay, and a pet that has just eaten refuses
// the next treat instead of eating indefinitely.
careReceived('feed:can');
assert.equal(careState(), 'eating');
assert.equal(careHunger(), 10);
frame(clock += 2500);
careReceived('feed:fish');
frame(clock += 16);
assert.equal(careState(), null, 'a full pet does not start another meal');
assert.equal(careHunger(), 10, 'and the refused treat changes nothing');
assert.equal(speech.textContent, '我刚吃饱啦，先存着好不好～');

// The cat teaser: the wand swings over the pet, the pet lunges, and each catch
// is worth a point.
careReceived('toy');
frame(clock += 16);
assert.equal(careState(), 'toy');
assert.equal(speech.textContent, '陪我玩一会儿逗猫棒！再点我一下就收起来～');
// The wand lives on the same canvas as the pet, so it is part of the hit test by
// default — it has to be carved out or the window swallows desktop clicks.
const wandHead = context.careToySwing(16);
assert.equal(browser.__boolooHitTest(wandHead.x, wandHead.y), false,
  'the wand must stay click-through');
assert.equal(browser.__boolooHitTest(150, 175), true, 'the pet itself is still clickable');

const affectionBeforeCatch = browser.__boolooLiteState().affinity;
clock += 1000;
frame(clock);
assert.equal(browser.__boolooLiteState().action, 'wave', 'the first lunge swats with a paw');
clock += 800;
frame(clock);
assert.equal(browser.__boolooLiteState().affinity, affectionBeforeCatch + 1, 'a catch is worth one point');
assert.equal(speech.textContent, '抓到了！');

// Touching the pet stops the session, with a summary of how it went.
careDown(150, 175);
canvasEvents.get('mousemove')({ button: 0, offsetX: 150, offsetY: 175, screenX: 100, screenY: 100, buttons: 0 });
windowEvents.get('mouseup')();
assert.equal(careState(), null, 'a tap ends the play session');
assert.equal(speech.textContent, '玩够啦，谢谢陪我～ 抓到 1 次');

console.log('Petting, taps, holds, blinking, affinity, reminders, load reactions, daily ' +
  'counters, health plan, dreams, actions, language switch, update notice, feeding and ' +
  'the cat teaser: passed');

// ---------- dropping the pet (no more throwing) ----------
// However fast the drag ends, the pet is never thrown: the release hands
// the decision to Rust (snap-perch after an edge dwell, otherwise an
// umbrella float-down), and the renderer itself moves nothing.
const throwDown = (x, y) => canvasEvents.get('mousedown')({ button: 0, offsetX: 120, offsetY: 200, screenX: x, screenY: y, preventDefault() {} });
const throwMove = (x, y, buttons = 1) => canvasEvents.get('mousemove')({ button: 0, offsetX: 120, offsetY: 200, screenX: x, screenY: y, buttons });
const throwFrames = (count, step = 16) => { for (let i = 0; i < count; i++) frame(clock += step); };

const beforeDrop = moves.length;
const dropsBefore = karinaDrops;
throwDown(400, 400);
clock += 10; throwMove(440, 400);
clock += 10; throwMove(480, 400);
throwMove(520, 400, 0);           // released while moving fast: still no throw
await tick();
throwFrames(20);
assert.equal(moves.length, beforeDrop, 'a fast release must not throw the pet');
assert.equal(karinaDrops, dropsBefore + 1, 'the drop decision goes to Rust exactly once');

// A slow placement is also a drop decision for Rust, not a renderer move.
throwDown(400, 400);
clock += 100; throwMove(410, 400);
clock += 100; throwMove(412, 400, 0);
await tick();
throwFrames(10);
assert.equal(moves.length, beforeDrop, 'putting the pet down moves nothing in the renderer');
assert.equal(karinaDrops, dropsBefore + 2, 'every drag release is one drop decision');
assert.ok(!browser.__petError, browser.__petError);

console.log('Dropped pet: no throw, Rust decides snap vs umbrella descent: passed');

// ---------- weather vs drag ----------
// A weather moment (long-idle trigger) must end the moment a drag starts:
// no cloud over the held pose, no outfit over the snap preview or the
// perch after release, and no resuming once she is put down. A start that
// was merely scheduled when the drag began is invalidated too.
const fireIdleWeather = async () => {
  timeoutCallbacks.length = 0;
  idleCheckReceived();
  const scheduled = timeoutCallbacks.find(t => t.delay === 7000);
  assert.ok(scheduled, 'the idle knock should schedule a weather moment');
  scheduled.callback();
  await tick();
};
await fireIdleWeather();
assert.equal(browser.__boolooLiteState().weather, 'rain', 'idle weather should start');
assert.equal(weatherHoldCalls.at(-1), true,
  'starting weather must tell Rust to hold her in place until it finishes');
frame(clock += 16);
throwDown(400, 400);
clock += 10; throwMove(430, 400);   // past the drag threshold: held by the scruff
assert.equal(browser.__boolooLiteState().weather, null,
  'starting a drag must cancel the weather moment at once');
assert.equal(weatherHoldCalls.at(-1), false,
  'cancelling weather must release the Rust hold at once');
const clearsAfterDrag = weatherClears;
frame(clock += 16);
assert.ok(weatherClears > clearsAfterDrag, 'the weather overlay is cleared, not left painted');
throwMove(460, 400, 0);             // released: snap-perch or descent, either way no weather
await tick();
throwFrames(10);
assert.equal(browser.__boolooLiteState().weather, null,
  'weather must not resume after the drop');

// Scheduled but not yet started, then dragged: drag cancels a playing
// moment, but a pending one is still owed and plays once she is put down
// somewhere it fits.
timeoutCallbacks.length = 0;
idleCheckReceived();
const pending = timeoutCallbacks.find(t => t.delay === 7000);
throwDown(400, 400);
clock += 10; throwMove(430, 400);
throwMove(460, 400, 0);
await tick();
pending.callback();
await tick();
assert.equal(browser.__boolooLiteState().weather, 'rain',
  'a pending weather start must survive a drag and play after it');
perchEdgeReceived('bottom');
assert.equal(browser.__boolooLiteState().weather, null, 'and a perch arrival cancels it again');
perchEdgeReceived('none');
assert.ok(!browser.__petError, browser.__petError);

console.log('Weather vs drag: drag cancels, drop does not resume: passed');

// ---------- weather vs perch ----------
// Weather must not start while she is draped on a side/bottom edge or
// crawling to one (the outfit pose is foot-anchored, the perch pose is
// edge-anchored: mixing them left her standing half in the frame), and
// moving into such a perch mid-moment cancels it. A top edge is fine.
perchEdgeReceived('left');
await fireIdleWeather();
assert.equal(browser.__boolooLiteState().weather, null,
  'weather must not start while side-perched');
perchEdgeReceived('moving:right');
await fireIdleWeather();
assert.equal(browser.__boolooLiteState().weather, null,
  'weather must not start while crawling to an edge');
perchEdgeReceived('top');
await fireIdleWeather();
assert.equal(browser.__boolooLiteState().weather, 'rain',
  'weather may start while top-perched');
perchEdgeReceived('bottom');
assert.equal(browser.__boolooLiteState().weather, null,
  'moving into a bottom perch cancels the weather at once');
perchEdgeReceived('none');
await fireIdleWeather();
assert.equal(browser.__boolooLiteState().weather, 'rain',
  'weather starts again once she is off the edge');
perchEdgeReceived('taskbar');
assert.equal(browser.__boolooLiteState().weather, null,
  'the taskbar seat cancels the weather too');
perchEdgeReceived('none');
assert.ok(!browser.__petError, browser.__petError);

console.log('Weather vs perch: no start on side/bottom/crawl, cancel on arrival: passed');

// ---------- weather hold: natural end releases ----------
// 天气播完她再爬过去: the hold goes up when the moment starts and comes
// down when it finishes on its own, so Rust can pay the deferred follow.
await fireIdleWeather();
assert.equal(browser.__boolooLiteState().weather, 'rain', 'weather starts for the hold test');
assert.equal(weatherHoldCalls.at(-1), true, 'hold is up while weather plays');
frame(clock += 91_000);            // past the longest moment (65-90 s)
assert.equal(browser.__boolooLiteState().weather, null, 'weather ends on time');
assert.equal(weatherHoldCalls.at(-1), false,
  'natural end must release the hold so she can crawl over');
assert.ok(!browser.__petError, browser.__petError);

console.log('Weather hold: up at start, down at natural end/cancel: passed');

// ---------- announce gate + bubble priorities ----------
// While the sign is up (or she is hidden/dragging/asleep) messages and
// timers defer without consuming anything; queued messages re-check the
// gate when they fire instead of overriding the sign.
const fireTimers = (delay) => {
  const due = timeoutCallbacks.filter(t => t.delay === delay);
  for (const t of due) timeoutCallbacks.splice(timeoutCallbacks.indexOf(t), 1);
  due.forEach(t => t.callback());
  return due.length;
};
config({ ...quiet, statsDays: [dayKeyOf(wallClock)] });
perchEdgeReceived('none');
clock += 30_000; // wake from any nap: this block tests the sign gate, not sleep
frame(clock);
speech.hidden = true;
sign.hidden = false;
sign.textContent = '⏰ 交周报';
karinaMessages.push({ id: 'gate-1', text: '门后的消息' });
wallClock += 21_000;
intervals[0]();
await tick();
assert.equal(karinaMessages.length, 1, 'a message behind the sign is not consumed');
assert.notEqual(speech.textContent, '门后的消息', 'and does not override the sign');
sign.hidden = true;
wallClock += 4000;
intervals[0]();
await tick();
assert.equal(speech.textContent, '门后的消息', 'the message announces once the gate opens');
assert.equal(browser.__boolooLiteState().speechPriority, 3, 'a Karina message is top priority');

// A queued second message re-checks the gate at fire time.
karinaMessages.push({ id: 'gate-2', text: '第一条' }, { id: 'gate-3', text: '第二条' });
wallClock += 21_000;
intervals[0]();
await tick();
assert.equal(speech.textContent, '第一条');
sign.hidden = false;
fireTimers(7000);
await tick();
assert.equal(speech.textContent, '第一条', 'the queued message waits behind the sign');
assert.equal(sign.hidden, false, 'and the sign is not overridden');
sign.hidden = true;
fireTimers(3000);
await tick();
assert.equal(speech.textContent, '第二条', 'then it announces, not dropped');

// Typing cheer / clipboard prompt respect their toggles and the gate.
clock += 7000;
speech.hidden = true;
config({ ...quiet, typingCheerEnabled: false, clipboardPromptEnabled: false });
typingCheerReceived();
clipboardReceived();
assert.equal(speech.hidden, true, 'disabled typing cheer / clipboard prompt stay silent');
config({ ...quiet, typingCheerEnabled: true, clipboardPromptEnabled: true });
sign.hidden = false;
typingCheerReceived();
assert.equal(speech.hidden, true, 'typing cheer defers behind the sign');
sign.hidden = true;
fireTimers(2000);
assert.equal(speech.hidden, false, 'and cheers once the gate opens');
clock += 5000;
speech.hidden = true;
clipboardReceived();
assert.match(speech.textContent, /总结/, 'clipboard prompt speaks when enabled and free');
console.log('Announce gate: deferral, queue re-check, toggles: passed');

// ---------- startup weather: blocked by perch, then plays once ----------
config({ ...quiet });
speech.hidden = true;
perchEdgeReceived('left');
startupWeatherCallback();
await tick();
assert.equal(browser.__boolooLiteState().weather, null, 'startup weather cannot play side-perched');
assert.equal(browser.__boolooLiteState().weatherPending, true, 'but it stays owed');
fireTimers(5000);
await tick();
assert.equal(browser.__boolooLiteState().weather, null, 'blocked retries do not consume it');
assert.equal(browser.__boolooLiteState().weatherPending, true);
perchEdgeReceived('none');
fireTimers(1500);
await tick();
assert.equal(browser.__boolooLiteState().weather, 'rain',
  'startup weather plays once she is somewhere it fits');
assert.equal(browser.__boolooLiteState().weatherPending, false, 'and is no longer owed');
perchEdgeReceived('bottom');
perchEdgeReceived('none');
console.log('Startup weather: perch-blocked waits, then plays: passed');

// ---------- file-drop switches are separate ----------
config({ ...quiet, fileDropReactions: false, fileDropInboxEnabled: true,
  statsDays: [dayKeyOf(wallClock)] });
speech.hidden = true;
speech.textContent = '';
const inboxBefore = inboxDrops.length;
fileDropReceived({ paths: ['C:\\work\\a.pdf'], position: { x: 300, y: 350 } });
await tick();
assert.equal(inboxDrops.length, inboxBefore + 1, 'reactions off still transfers to the inbox');
assert.equal(speech.textContent, '', 'but no reaction bubble');
config({ ...quiet, fileDropReactions: true, fileDropInboxEnabled: false,
  statsDays: [dayKeyOf(wallClock)] });
fileDropReceived({ paths: ['C:\\work\\b.pdf'], position: { x: 300, y: 350 } });
await tick();
assert.equal(inboxDrops.length, inboxBefore + 1, 'inbox off does not transfer');
assert.notEqual(speech.textContent, '', 'but the reaction bubble still shows');
console.log('File drop: bubble and inbox switches are independent: passed');

// ---------- perch pose priority + right preview mirror ----------
config({ ...quiet, skin: 'pack', currentPetId: 'karina' });
await tick();
await tick();
const perchSideFrame = [300, 200];
const sleepFrame = [200, 100];
perchEdgeReceived('left');
frame(clock += 16);
assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame, 'side perch draws the perch pose');
for (const action of ['wave', 'yawn', 'stretch', 'scratch']) {
  actionReceived(action);
  frame(clock += 100);
  assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame,
    `${action} while side-perched must not swap to a standing pose`);
  frame(clock += 2600);
}
fileHoverReceived(true, { x: 300, y: 350 });
frame(clock += 16);
assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame, 'file hover keeps the perch pose');
fileHoverReceived(false);
careReceived('tray');
frame(clock += 16);
assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame, 'the tray keeps the perch pose');
tap(150, 175);
windowEvents.get('mouseup')();
careReceived('toy');
frame(clock += 1100);
assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame, 'the toy pounce keeps the perch pose');
tap(150, 175);
windowEvents.get('mouseup')();
clock += 400;
tap(120, 175);
clock += 100;
tap(120, 175);
frame(clock += 100);
assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame, 'double-tap wave keeps the perch pose');
assert.equal(hearts.hidden, false, 'double tap still shows hearts');
frame(clock += 2600);
canvasEvents.get('mousedown')({ button: 0, offsetX: 120, offsetY: 175, screenX: 100, screenY: 100 });
frame(clock += 800);
assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame, 'long-press scratch keeps the perch pose');
windowEvents.get('mouseup')();
frame(clock += 2600);

// Taskbar seat: same anchor rule.
perchEdgeReceived('taskbar');
actionReceived('wave');
frame(clock += 100);
assert.deepEqual(lastDraw.slice(1, 3), sleepFrame, 'wave on the taskbar seat keeps the seat pose');
frame(clock += 2600);
fileHoverReceived(true, { x: 300, y: 350 });
frame(clock += 16);
assert.deepEqual(lastDraw.slice(1, 3), sleepFrame, 'file hover on the seat keeps the seat pose');
fileHoverReceived(false);

// Top perch is unaffected: a wave still swaps pose there.
perchEdgeReceived('top');
actionReceived('wave');
frame(clock += 100);
assert.deepEqual(lastDraw.slice(1, 3), [200, 0], 'top perch wave uses the wave pose');
frame(clock += 2600);

// Right snap preview mirrors the side pose; left does not.
throwDown(400, 400);
clock += 10; throwMove(430, 400);
perchEdgeReceived('preview:right');
transforms.length = 0;
frame(clock += 16);
assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame, 'right preview draws the side pose');
assert.ok(transforms.some(([x]) => x === -1), 'right preview mirrors it');
perchEdgeReceived('preview:left');
transforms.length = 0;
frame(clock += 16);
assert.ok(!transforms.some(([x]) => x === -1), 'left preview does not mirror');
throwMove(460, 400, 0);
await tick();
assert.equal(browser.__boolooLiteState().previewEdge, null, 'release clears the preview');
console.log('Perch pose priority + right preview mirror: passed');

// ---------- flag watchdogs ----------
perchEdgeReceived('preview:right');
frame(clock += 16);
assert.equal(browser.__boolooLiteState().previewEdge, null,
  'a preview with no drag behind it is cleared');
perchEdgeReceived('descend');
assert.equal(browser.__boolooLiteState().descending, true);
frame(clock += 21_000);
assert.equal(browser.__boolooLiteState().descending, false, 'a stuck descent times out');
fileHoverReceived(true, { x: 300, y: 350 });
assert.equal(browser.__boolooLiteState().fileHover, true);
frame(clock += 7000);
assert.equal(browser.__boolooLiteState().fileHover, false, 'a stuck file hover times out');
perchEdgeReceived('taskbar');
assert.equal(browser.__boolooLiteState().taskbarSit, true);
frame(clock += 181_000);
assert.equal(browser.__boolooLiteState().taskbarSit, false, 'a stuck taskbar sit times out');
perchEdgeReceived('none');
assert.ok(!browser.__petError, browser.__petError);
console.log('Flag watchdogs: preview/descend/hover/taskbar timeouts: passed');


// ---------- shy hide: per-edge slide + clip, ground cover-face ----------
config({ ...quiet, skin: 'pack', currentPetId: 'karina' });
await tick();
const rapidPats = () => { for (let i = 0; i < 8; i++) { clock += 120; tap(150, 175); } };
const shyState = () => browser.__boolooLiteState();

// Window left edge: she flips around the edge line to behind the window
// and slides towards the interior; the clip on x=150 keeps only the
// outside half-face peek. (Draw x drops by the slide because the mirror
// flips its sign — the final canvas slide is into the window.)
perchEdgeReceived('left');
frame(clock += 16);
const leftNormalDx = lastDraw[5];
clipRects.length = 0;
transforms.length = 0;
rapidPats();
assert.equal(shyState().shy, 'left', 'rapid pats on the left edge hide behind it');
assert.equal(speech.textContent, '别摸啦……害羞了，先躲一下。', 'first shy line');
frame(clock += 400);
assert.equal(shyState().shyDepth, 1, 'fully tucked after the 0.4 s slide');
assert.deepEqual(clipRects.at(-1), [0, 0, 150, 300], 'left clip keeps the outside of the edge line');
assert.deepEqual(lastDraw.slice(1, 3), perchSideFrame, 'left shy keeps the side pose');
assert.ok(transforms.some(([x]) => x === -1), 'window-left shy flips behind the window');
assert.ok(Math.abs(lastDraw[5] - (leftNormalDx - 0.11 * lastDraw[7])) < 0.01,
  'draw slide is the mirrored final slide into the window');
assert.ok(shyState().bounds.x + shyState().bounds.w <= 150, 'only the exposed part is visible/clickable');
assert.ok(shyState().bounds.w > 55 && shyState().bounds.w < 90,
  'exposed bounds are half-face sized, not a strip and not the whole sprite');
// Tapping the exposed part: shiver + hearts, hide neither ends nor extends.
clock += 120; tap(100, 175);
assert.equal(shyState().shy, 'left', 'ear tap does not end the hide');
assert.equal(hearts.hidden, false, 'ear tap shows hearts');
// Crawl cancels.
perchEdgeReceived('moving:right');
assert.equal(shyState().shy, null, 'crawling to a new edge cancels the hide');
perchEdgeReceived('right');
frame(clock += 16);

// Window right edge: flips to behind the window (perch mirror off),
// slides towards the interior, clip keeps the outside.
clipRects.length = 0;
transforms.length = 0;
rapidPats();
assert.equal(shyState().shy, 'right');
assert.equal(speech.textContent, '呜……要被摸秃了', 'shy lines rotate');
frame(clock += 400);
assert.deepEqual(clipRects.at(-1), [150, 0, 150, 300], 'right clip keeps the outside of the edge line');
assert.ok(!transforms.some(([x]) => x === -1), 'window-right shy flips behind the window (mirror off)');
assert.ok(shyState().bounds.x >= 150, 'exposed part is outside the right edge');
assert.ok(shyState().bounds.w > 55 && shyState().bounds.w < 90,
  'exposed bounds are half-face sized, not a strip and not the whole sprite');
// Drag start cancels.
canvasEvents.get('mousedown')({ button: 0, offsetX: 200, offsetY: 175, screenX: 100, screenY: 100 });
canvasEvents.get('mousemove')({ button: 0, offsetX: 200, offsetY: 175, screenX: 130, screenY: 100, buttons: 1 });
assert.equal(shyState().shy, null, 'drag start cancels the hide');
windowEvents.get('mouseup')();
await tick();

// Screen left edge: behind it is off-screen, so she keeps the perch
// mirror, slides left off-screen, and the clip keeps the on-screen
// side (x>=150) — clipping the outside made her vanish whole in 0.7.8.
perchEdgeReceived('screen:left');
frame(clock += 16);
const screenLeftNormalDx = lastDraw[5];
clipRects.length = 0;
transforms.length = 0;
rapidPats();
assert.equal(shyState().shy, 'screen-left', 'screen-left context is tracked apart from window-left');
frame(clock += 400);
assert.deepEqual(clipRects.at(-1), [150, 0, 150, 300], 'screen-left clip keeps the on-screen side');
assert.ok(!transforms.some(([x]) => x === -1), 'screen-left shy keeps the perch mirror');
assert.ok(lastDraw[5] < screenLeftNormalDx, 'she slides left, off-screen');
assert.ok(shyState().bounds.x >= 150, 'exposed part stays on screen');
assert.ok(shyState().bounds.w > 55 && shyState().bounds.w < 90,
  'exposed bounds are half-face sized, not a strip and not the whole sprite');

// Screen right edge: mirrored perch pose slides right off-screen, clip
// keeps x<=150. Final canvas motion is rightwards even though draw x
// drops (the mirror flips the slide sign).
perchEdgeReceived('screen:right');
frame(clock += 16);
const screenRightNormalBoundsX = shyState().bounds.x;
clipRects.length = 0;
transforms.length = 0;
rapidPats();
assert.equal(shyState().shy, 'screen-right');
frame(clock += 400);
assert.deepEqual(clipRects.at(-1), [0, 0, 150, 300], 'screen-right clip keeps the on-screen side');
assert.ok(transforms.some(([x]) => x === -1), 'screen-right shy keeps the perch mirror');
assert.ok(shyState().bounds.x > screenRightNormalBoundsX, 'final canvas slide is right, off-screen');
assert.ok(shyState().bounds.x + shyState().bounds.w <= 150, 'exposed part stays on screen');
assert.ok(shyState().bounds.w > 55 && shyState().bounds.w < 90,
  'exposed bounds are half-face sized, not a strip and not the whole sprite');

// Top edge: ducks behind the top edge, clip on y=210, top pose kept.
perchEdgeReceived('top');
frame(clock += 16);
clipRects.length = 0;
rapidPats();
assert.equal(shyState().shy, 'top');
frame(clock += 400);
assert.deepEqual(clipRects.at(-1), [0, 0, 300, 210], 'top clip is the edge line');
assert.deepEqual(lastDraw.slice(1, 3), [100, 200], 'top shy keeps the perch-top pose');
assert.ok(shyState().bounds.y + shyState().bounds.h <= 210, 'nothing shows below the top edge');
// A Karina message cancels: she comes out to deliver it.
karinaMessages.push({ id: 'shy-msg', text: '出来一下' });
wallClock += 21_000;
intervals[0]();
await tick();
assert.equal(shyState().shy, null, 'a message cancels the hide');
assert.equal(speech.textContent, '出来一下');

// Bottom edge: slides down behind it, ears/eyes above the line.
perchEdgeReceived('bottom');
frame(clock += 16);
clipRects.length = 0;
rapidPats();
assert.equal(shyState().shy, 'bottom');
frame(clock += 400);
assert.deepEqual(clipRects.at(-1), [0, 0, 300, 210], 'bottom clip is the edge line');
assert.deepEqual(lastDraw.slice(1, 3), [200, 200], 'bottom shy keeps the perch-bottom pose');
assert.ok(shyState().bounds.y + shyState().bounds.h <= 210, 'nothing shows below the bottom edge');
// Descent cancels.
perchEdgeReceived('descend');
assert.equal(shyState().shy, null, 'descent cancels the hide');
perchEdgeReceived('landed');
frame(clock += 16);

// Taskbar seat: sinks behind the taskbar top edge.
perchEdgeReceived('taskbar');
frame(clock += 16);
clipRects.length = 0;
rapidPats();
assert.equal(shyState().shy, 'taskbar', 'taskbar seat hides behind the taskbar');
frame(clock += 400);
assert.deepEqual(clipRects.at(-1), [0, 0, 300, 210], 'taskbar clip is its top edge');
assert.deepEqual(lastDraw.slice(1, 3), sleepFrame, 'taskbar shy keeps the seat pose');
assert.ok(shyState().bounds.y + shyState().bounds.h <= 210, 'nothing shows below the taskbar line');
// Hide/fullscreen cancels.
perchEdgeReceived('hidden');
assert.equal(shyState().shy, null, 'hiding cancels the shy hide');
perchEdgeReceived('visible');
perchEdgeReceived('none');
frame(clock += 16);

// Ground: no frame, no slide, no clip — cover-face in place.
clipRects.length = 0;
rapidPats();
assert.equal(shyState().shy, 'ground', 'ground pats cover her face instead of sinking');
frame(clock += 400);
assert.equal(clipRects.length, 0, 'ground shy never clips (no floating ears)');
assert.deepEqual(lastDraw.slice(1, 3), [100, 0], 'ground shy uses the click/cover-face pose');
// Two-stage peek: partway out, pause, then fully out; watchdog restores.
frame(clock += 2600);
const peekDepth = shyState().shyDepth;
assert.ok(peekDepth > 0 && peekDepth < 1, 'peek-out passes through a partial stage');
frame(clock += 500);
assert.equal(shyState().shy, null, 'hide ends itself after ~3.4 s');
rapidPats();
assert.equal(shyState().shy, 'ground');
frame(clock += 6000);
assert.equal(shyState().shy, null, 'watchdog force-restores a stuck hide');
assert.ok(!browser.__petError, browser.__petError);
console.log('Shy hide: per-edge slide/clip, taskbar, ground cover-face, cancels: passed');

// ---------- Karina smart lines: batch pool ----------
// Karina writes a batch a few times a day; the pet draws locally —
// proactively every few minutes and on pats — without repeating until
// the pool reshuffles. Stale batches and the toggle fall back to the
// fixed pool, and night is quiet.
config({ ...quiet });
perchEdgeReceived('none');
frame(clock += 4000); // shy watchdog long past, hide fully over
const noon = new Date(); noon.setHours(12, 0, 0, 0);
wallClock = noon.getTime();
smartBatch = {
  generated_at: new Date(wallClock - 60_000).toISOString(),
  lines: [
    { text: '主动一：今天一起装了桌宠', kind: 'proactive' },
    { text: '主动二：MBC 今晚见', kind: 'proactive' },
    { text: '摸头智能句', kind: 'pet' },
    { text: '双击智能句', kind: 'double' },
    { text: '长按智能句', kind: 'longpress' },
    { text: '深夜限定句', kind: 'proactive', hours: [23, 24] },
    { text: '长'.repeat(80), kind: 'any' },
  ],
};
intervals[0](); // loads the batch
await tick();
clock += 40 * 60_000; // past any night/busy deferral and the 4-7 minute interval
intervals[0]();
await tick();
clock += 3 * 60_000; // batch load lands, retry speaks
intervals[0]();
await tick();
const proactiveSeen = new Set([speech.textContent]);
assert.match(speech.textContent, /^主动[一二]：|长{60}$/,
  'proactive smart line speaks in daytime');
assert.ok(speech.textContent.length <= 60, 'smart lines truncate to 60 chars');
frame(clock += 6000); // bubble expires
clock += 8 * 60_000;
intervals[0]();
await tick();
assert.ok(!proactiveSeen.has(speech.textContent),
  'proactive lines do not repeat before the pool reshuffles');
proactiveSeen.add(speech.textContent);
frame(clock += 6000);
clock += 8 * 60_000;
intervals[0]();
await tick();
assert.ok(!proactiveSeen.has(speech.textContent),
  'third proactive draw is the last fresh one (hours window respected)');
frame(clock += 6000);

// Pats draw their own kind first.
clock += 400;
tap(150, 175);
frame(clock += 6000); // an affinity level-up line may answer the first poke
tap(150, 175);
assert.equal(speech.textContent, '摸头智能句', 'poke draws the pet smart line');
clock += 400;
tap(150, 175);
clock += 100;
tap(150, 175);
assert.equal(speech.textContent, '双击智能句', 'double tap draws the double smart line');
clock += 400;
canvasEvents.get('mousedown')({ button: 0, offsetX: 150, offsetY: 175, screenX: 100, screenY: 100 });
frame(clock += 800);
assert.equal(speech.textContent, '长按智能句', 'long press draws the longpress smart line');
windowEvents.get('mouseup')();
frame(clock += 3000);

// Toggle off: clicks fall back to the fixed pool, no proactive chat.
config({ ...quiet, karinaSmartReply: false });
clock += 400;
tap(150, 175);
assert.notEqual(speech.textContent, '摸头智能句', 'toggle off: fixed pool answers');
speech.hidden = true;
clock += 40 * 60_000;
intervals[0]();
await tick();
assert.equal(speech.hidden, true, 'toggle off: no proactive smart line');
config({ ...quiet, karinaSmartReply: true });

// Expired batch (>48 h): everything falls back, nothing errors.
smartBatch = {
  generated_at: new Date(wallClock - 49 * 60 * 60_000).toISOString(),
  lines: [{ text: '过期智能句', kind: 'pet' }, { text: '过期主动句', kind: 'proactive' }],
};
clock += 11 * 60_000; // past the 10-minute reload
intervals[0]();
await tick();
clock += 400;
tap(150, 175);
assert.notEqual(speech.textContent, '过期智能句', 'expired batch falls back to fixed pool');
speech.hidden = true;
clock += 40 * 60_000;
intervals[0]();
await tick();
assert.notEqual(speech.textContent, '过期主动句', 'expired batch: no proactive smart line');

// Night: a fresh batch stays quiet after 23:30.
smartBatch = {
  generated_at: new Date(wallClock - 60_000).toISOString(),
  lines: [{ text: '夜间不该说', kind: 'proactive' }],
};
const night = new Date(); night.setHours(23, 45, 0, 0);
wallClock = night.getTime();
clock += 11 * 60_000;
intervals[0]();
await tick();
speech.hidden = true;
clock += 40 * 60_000;
intervals[0]();
await tick();
assert.equal(speech.hidden, true, 'no proactive smart line at night');
assert.ok(!browser.__petError, browser.__petError);
console.log('Karina smart lines: pool/no-repeat/expiry/night/toggle: passed');
