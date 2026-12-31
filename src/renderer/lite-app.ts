/** The desktop pet canvas, shared by Bulu, imported packs and photos. */
(() => {
  const canvas = document.getElementById('pet-canvas') as HTMLCanvasElement;
  const speech = document.getElementById('pet-speech') as HTMLDivElement;
  const hearts = document.getElementById('pet-hearts') as HTMLDivElement;
  const dream = document.getElementById('pet-dream') as HTMLDivElement;
  // The reminder sign and the load badge are optional elements: a harness (or an
  // older page) without them must not take the whole pet loop down.
  const sign = document.getElementById('pet-sign') as HTMLDivElement | undefined;
  const mood = document.getElementById('pet-mood') as HTMLDivElement | undefined;
  const affinityChip = document.getElementById('pet-affinity') as HTMLDivElement | undefined;
  const ctx = canvas.getContext('2d', { willReadFrequently: true })!;
  // Weather (a little cloud over her head) draws on its own overlay canvas:
  // pointer-events none in CSS and absent from the hit test, so rain can
  // never swallow a click meant for the pet or the desktop.
  const weatherCanvas = document.getElementById('pet-weather') as HTMLCanvasElement | null;
  const wctx = weatherCanvas?.getContext('2d') ?? null;

  // Every Mac is Retina and Windows machines frequently sit at 125–150%, while the
  // pet is pixel art: the backing store has to match the device pixels or the
  // compositor stretches it into a blur. All drawing stays in 300x300 CSS units;
  // only the bitmap and the base transform scale.
  let dpr = Math.max(1, Math.min(3, window.devicePixelRatio || 1));
  canvas.width = Math.round(300 * dpr);
  canvas.height = Math.round(300 * dpr);
  ctx.scale(dpr, dpr);
  if (weatherCanvas && wctx) {
    weatherCanvas.width = Math.round(300 * dpr);
    weatherCanvas.height = Math.round(300 * dpr);
    wctx.scale(dpr, dpr);
  }

  /** Dragging the pet onto a display with another scale changes the ratio live. */
  function syncPixelRatio() {
    const next = Math.max(1, Math.min(3, window.devicePixelRatio || 1));
    if (next === dpr) return;
    dpr = next;
    // Assigning the bitmap size resets the context, so the transform is reapplied.
    canvas.width = Math.round(300 * next);
    canvas.height = Math.round(300 * next);
    ctx.scale(next, next);
    if (weatherCanvas && wctx) {
      weatherCanvas.width = Math.round(300 * next);
      weatherCanvas.height = Math.round(300 * next);
      wctx.scale(next, next);
    }
  }

  function artwork(file: string) {
    const image = new Image();
    image.onload = scheduleFrame;
    image.src = '../assets/animated-pets/' + file;
    return image;
  }
  const bulu = artwork('bulu.png');
  const buluWalk = artwork('bulu-walk.webp');
  const buluAirborne = artwork('bulu-airborne.webp');
  // Keep only the most recently requested action decoded. A single sheet
  // of all five would use 34 MiB even if the pet never waved.
  let clip: { kind: PetAction; image: HTMLImageElement } | null = null;
  const actionMs = { wave: 1920, groom: 2140, stretch: 2360, yawn: 2200, scratch: 1860 };
  type PetAction = keyof typeof actionMs;
  type PetRegion = 'head' | 'body';
  const ACTION_FRAMES = 48;
  const REACH_MS = 215;
  const TURN_MS = 320;
  const LAND_MS = 460;
  const BLINK_MS = 192;
  const BLINK_GAP_MS = 3200;
  const BLINK_JITTER_MS = 5200;
  const OUTLINE_OFFSETS: ReadonlyArray<readonly [number, number]> =
    [[-1, 0], [1, 0], [0, -1], [0, 1], [-1, -1], [1, -1], [-1, 1], [1, 1]];
  let activeAction: { kind: PetAction; started: number; duration: number } | null = null;
  let config: AppConfig | null = null;
  let custom: LitePreparedImage | null = null;
  /** White silhouette of `custom`, drawn under it when the outline is on. */
  let customOutline: HTMLCanvasElement | null = null;
  /** The installed pet pack the config points at, once its sheet has decoded. */
  let pack: { entry: LitePetPackEntry; sheet: HTMLImageElement } | null = null;
  /**
   * Which of the pack's animations is playing, and when it started.
   *
   * A pack's frames come from its own `fps`, so the clock restarts whenever the
   * animation changes — otherwise switching from idle to walk would drop the pet
   * into the middle of the walk cycle.
   */
  let packAnimation = '';
  let packAnimationStartedAt = 0;
  let loadSerial = 0;
  let facing: -1 | 1 = 1;
  let dragging = false;
  let pressed = false;
  let pressAt = { x: 0, y: 0 };
  let lastDragScreenX = 0;
  let nextSleep = performance.now() + 90_000;
  let sleepUntil = 0;
  let walkUntil = 0;
  /**
   * When the current walk started, or 0 when the pet is not walking.
   *
   * The gait is measured from here instead of from the wall clock, so a walk
   * always begins on frame 0 and the body bob is in phase with the legs from the
   * first step. Cleared as soon as the pet leaves the walking state (see `draw`).
   */
  let gaitStartedAt = 0;
  /**
   * The pet's flight after a throw, or null when it is not airborne.
   *
   * `bounds` is the work-area box Rust computed for this throw (see
   * src/renderer/lite-throw.ts); the loop integrates it in `stepFlight`.
   */
  let flight: (ThrowState & {
    at: number; bounds: ThrowBounds; visual: PetBox; scale: number;
    elapsed: number; angle: number; phase: number;
    impact: number; impactAt: number; turnAt: number; turnTo: -1 | 1;
  }) | null = null;
  let launchPending = false;
  let gestureId = 0;
  let landedAt = -Infinity;
  let previousPose = '';
  let poseStartedAt = 0;
  let poseWake = Infinity;
  let settleUntil = 0;
  /** The tail of the drag, sampled in screen px + ms, for the release velocity. */
  const dragSamples: ThrowSample[] = [];
  let nextWalk = performance.now() + 5000;
  let clickUntil = 0;
  let speechTimer: number | null = null;
  let heartsTimer: number | null = null;
  let nextReminderAt = 0;
  let nextHourAt = 0;
  /** Wall clock of the last late-night sleep nudge (at most one per half hour). */
  let lastSleepNudgeAt = 0;
  /** When the Karina inbox is next checked for messages she left the pet. */
  let nextKarinaPollAt = 0;
  /** Message ids already announced this session, against an overlapping poll. */
  const seenKarinaIds = new Set<string>();
  /** The window edge she is draped over, announced by perch.rs. */
  let perchEdge: LitePerchEdge | null = null;
  /** Crawling to a new edge: -1 left, 1 right, 0 arrived. */
  let perchMoving: -1 | 0 | 1 = 0;
  /** When the current crawl began; a crawl takes at most ~1.6 s, so one
   * still "moving" after 3 s was interrupted and must not freeze her. */
  let perchMovingSince = 0;
  /** A file drag is hovering over her, waiting to be dropped. */
  // Inbox copies run in the background in Rust; the confirmation bubble
  // waits for the karina-inbox-done event. Queue the drops awaiting it.
  const inboxPending: { paths: string[]; reactions: boolean }[] = [];
  let fileHover = false;
  let fileHoverSaid = false;
  /** When each stuck-prone flag was last (re)armed; see the frame watchdog. */
  let fileHoverSince = 0;
  let previewSince = 0;
  let descendingSince = 0;
  let taskbarSitSince = 0;
  /** Hidden by the menu / a fullscreen foreground app, when Rust says so. */
  let petHidden = false;
  /** Smoothed lean towards the cursor while perched (logical px). */
  let leanX = 0;
  let leanY = 0;
  let leanTargetX = 0;
  let leanTargetY = 0;
  let lastCursorPollAt = 0;
  /** Knocking on the frame after a long idle spell, until this instant. */
  let knockUntil = 0;
  /** Outfit pose set from config / a Karina message ('' = normal). */
  let outfitName = '';
  /** True while she is dozing on an edge late at night (Zzz bubble). */
  let perchSleepy = false;
  /** Sitting on the taskbar for a bit (perch.rs sent her there). */
  let taskbarSit = false;
  /** Ground-plane activity announced by perch.rs ('walk'|'idle'|'sit'|'sleep'|'stretch'), or null. */
  let groundAct: string | null = null;
  /** Umbrella-floating (or hopping) down to a ground plane. */
  let descending = false;
  /** Edge whose snap preview is armed during a drag dwell. */
  let previewEdge: LitePerchEdge | null = null;
  /** Landing-shadow distance while dragging: 0..1, -1 hidden. */
  let shadowFraction = -1;
  /** Landing squash runs until this instant. */
  let landSquashUntil = 0;
  /**
   * Patted too much: a shy hide. On a frame edge she slides behind it
   * (clip on the edge line, ears/eyes/half-face peeking); on the ground
   * there is no frame, so she covers her face in place instead. The mode
   * is captured at trigger time — any state change that would move her
   * cancels the hide rather than letting it play against a stale edge.
   */
  let shy: {
    mode: LiteShyMode; startedAt: number; shiverUntil: number; earTaps: number;
  } | null = null;
  let shyLineIndex = 0;
  /**
   * Where she is, for shy-mode purposes, from perch.rs events. Tracked
   * separately because a tap's mousedown clears taskbarSit/groundAct
   * before the release that triggers the hide — reading those at trigger
   * time would call a taskbar seat "ground" and lose the frame.
   */
  let shyContext: LiteShyMode = 'ground';
  const tapTimes: number[] = [];
  /**
   * A weather moment: a little cloud over her head for about a minute.
   * Comes once after startup and again after a long idle spell; the
   * condition is Changsha's real weather (karina_weather), or a seasonal
   * guess when Karina has not refreshed the file.
   */
  type WeatherKind = KarinaWeather['condition'];
  let weather: {
    kind: WeatherKind; startedAt: number; until: number; lastAt: number;
    particles: Array<{ x: number; y: number; vx: number; vy: number; size: number; rot: number; vr: number }>;
    spawnCarry: number;
  } | null = null;
  /** Startup weather is owed once: pending from boot until it has played,
   *  however long she stays somewhere weather does not fit. Blocked-by-perch
   *  never counts against it and nothing but playing clears it. */
  let startupWeatherPending = false;
  /** Long-idle weather, likewise pending until it has played once. */
  let idleWeatherPending = false;
  let weatherStartInFlight = false;
  let weatherRetryTimer: number | null = null;
  let weatherRetryDueAt = 0;
  let weatherRetryToken = 0;
  /** Bumped whenever a weather moment is cancelled, so a start that was
   * already scheduled (idle knock, startup retry) or is still awaiting the
   * backend cannot resurrect the moment after the fact. */
  let weatherEpoch = 0;
  /** Next time she may hum a line to herself. */
  let nextHumAt = performance.now() + 20 * 60_000;
  let nextDreamAt = 0;
  let dreamUntil = 0;
  let dreamIndex = 0;
  let reminderRunning = false;
  let reminderRunId = 0;
  let pettingDistance = 0;
  let pettingTurns = 0;
  let pettingDirection = 0;
  let pettingLastX: number | null = null;
  let pettingLastAt = 0;
  let pettingCooldownUntil = 0;
  /** Which half of the pet the current stroke started on (head vs body). */
  let pettingRegion: PetRegion | null = null;
  /** Where the pointer went down, so a tap can be answered from its own region. */
  let pressRegion: PetRegion = 'body';
  let pressStartedAt = 0;
  let longPressFired = false;
  let lastTapAt = 0;
  let nextBlinkAt = 0;
  let blinkUntil = 0;
  let signTimer: number | null = null;
  /** Reminder ids already handed to the sign; the config update lands a tick later. */
  const handledReminders = new Set<string>();
  let load: SystemLoad | null = null;
  /** Consecutive polls above the "busy" threshold — one hot reading is noise. */
  let hotPolls = 0;
  /** -Infinity, not 0: the first hot streak has to be announced too. */
  let lastTiredAt = Number.NEGATIVE_INFINITY;
  let lowBatteryAnnounced = false;
  let wasCharging: boolean | null = null;
  let moodIcon = '';
  let moodUntil = 0;
  /** Health plan: when the look-away / drink-water nudges are next due. */
  let nextEyeRestAt = 0;
  let nextWaterAt = 0;
  /**
   * Daily counters that have not been written to the config yet. Clicking is
   * cheap and frequent, so the write is batched (see `flushDailyStats`) instead
   * of rewriting the config file on every tap.
   */
  const pendingStats: Record<string, DailyStat> = {};
  let statsFlushAt = 0;
  /** Days with a real interaction, pending merge into `statsDays`. */
  const daysToAdd = new Set<string>();
  /**
   * The achievement shelf this window owns. It is seeded from the config once,
   * then updated locally so a badge can be celebrated the moment it lands rather
   * than a config write later; `flushStats` writes the whole shelf with the rest
   * of the buffered counters.
   */
  let achievements: AchievementState = { unlocked: {}, counters: {} };
  let achievementsSeeded = false;
  let achievementsDirty = false;
  /** Achievement lines waiting for the pet to finish its current sentence. */
  const achievementQueue: string[] = [];
  let achievementQueueTimer: number | null = null;
  /**
   * The score and the lifetime click count the pet owns.
   *
   * They are kept here rather than re-read from the config on every award: a
   * write is batched, so the config the pet holds is briefly behind what it has
   * already handed out. `applyConfig` only ever raises these (an older config
   * cannot take points away), which keeps a late broadcast from losing any.
   */
  let affinityTotal = -1;
  let clicksTotal = -1;
  let affinityChipTimer: number | null = null;
  /**
   * When the pet last said something about affinity. A tap awards points *and*
   * answers the poke, and the poke line would otherwise land on top of a level-up
   * (or the once-a-day hello) that the same tap just triggered.
   */
  let affinitySpokeAt = 0;
  let lastEdgePoll = 0;
  let visibleRect: PetBox = { x: 86, y: 140, w: 128, h: 150 };
  let lastHover = false;
  // Feeding and the cat teaser (see lite-care.ts for the model). The tray is
  // open or it is not, at most one treat is being eaten at a time, and the toy
  // session carries its own clock so a pounce can be interrupted cleanly.
  let tray: CareTray | null = null;
  let eating: CareEating | null = null;
  let toy: CareToySession | null = null;
  /** The pet's needs, mirrored into `config.petStats`. */
  let needs: CareNeeds = { ...CARE_NEEDS_DEFAULT };
  /** Seeded once, from the first config the window sees: a later broadcast carries
   *  the value this window itself just wrote, and reading it back would undo the
   *  drift that happened in between. */
  let needsSeeded = false;
  let needsDirty = false;
  /** `performance.now()` of the last whole minute of hunger drift. */
  let hungerAt = 0;
  /** Wall clock of the last "I am hungry" line, so it cannot nag. */
  let lastHungryAt = Number.NEGATIVE_INFINITY;
  (window as unknown as Record<string, unknown>).__boolooLiteState = () => ({
    skin: config?.skin ?? null,
    customReady: !!custom,
    bounds: visibleRect,
    action: activeAction?.kind ?? null,
    weather: weather?.kind ?? null,
    weatherPending: startupWeatherPending || idleWeatherPending,
    perchEdge,
    perchMoving,
    shy: shy ? shy.mode : null,
    shyDepth: shy ? liteShyDepth(performance.now() - shy.startedAt) : 0,
    previewEdge,
    descending,
    fileHover,
    taskbarSit,
    speechPriority: speechBusy() ? speechPriority : -1,
    // The care loop: hunger (0 = full, 100 = starving) and what is on screen.
    hunger: needs.hunger,
    care: tray ? 'tray' : eating ? 'eating' : toy ? 'toy' : null,
    // The self-check reads these to prove the affinity model is live in a real
    // window: the score is a number and the level is one of the five.
    affinity: affinityTotal >= 0 ? affinityTotal : Number(config?.affinity) || 0,
    affinityLevel: affinityLevel(affinityTotal >= 0 ? affinityTotal : Number(config?.affinity) || 0),
  });

  function stopWalking() {
    if (!walkUntil) return;
    if (!pressed && !activeAction && !flight) {
      landedAt = Math.min(performance.now(), walkUntil) - 220;
    }
    walkUntil = 0;
    window.api.autoMoveStop();
    nextWalk = performance.now() + 4000 + Math.random() * 6000;
  }

  // ---------- the throw ----------
  /**
   * Remember one pointer position from the drag.
   *
   * The buffer's policy (how much of the gesture to keep) lives with the model, in
   * `throwRemember` — it is bounded by *time*, because a fixed sample count is a
   * different amount of gesture on a 125 Hz mouse than on a 1000 Hz one.
   */
  function sampleDrag(x: number, y: number) {
    throwRemember(dragSamples, x, y, performance.now());
  }

  /**
   * Turn the gesture that just ended into a flight.
   *
   * The launch position is read back from the window instead of assumed: while the
   * button was down Rust owned the cursor anchor (`drag_begin` / `drag_move`), so
   * the real position is the only trustworthy answer. A grab that happened while
   * these awaits were in flight wins — catching a thrown pet must not fight with
   * the throw that was already starting.
   *
   * `velocity` comes from the caller because the same judgement decides whether the
   * drop may dock the pet to a screen edge: a flick must not be nudged first, or the
   * flight would launch from somewhere the cursor never was.
   */
  async function launchThrow(velocity: ThrowVelocity | null) {
    dragSamples.length = 0;
    if (!velocity) return;
    const id = gestureId;
    launchPending = true;
    const visual = motionBox();
    try {
      const [x, y] = await window.api.getWindowPosition();
      if (id !== gestureId) return;
      const box = throwBounds(await window.api.flightBounds(visual));
      if (id !== gestureId || !box) return;
      // The pointer and throw constants use CSS pixels. Only the native
      // position and monitor bounds are expressed in physical pixels.
      const scale = window.devicePixelRatio || 1;
      const bounds = {
        minX: box.minX / scale, maxX: box.maxX / scale,
        minY: box.minY / scale, maxY: box.maxY / scale,
      };
      if (Math.abs(velocity.vx) > 120) facing = velocity.vx > 0 ? 1 : -1;
      flight = { x: x / scale, y: y / scale, ...velocity, at: performance.now(), bounds, visual, scale,
        elapsed: 0, phase: 0, angle: 0, impact: 0, impactAt: -Infinity,
        turnAt: -Infinity, turnTo: facing };
      activity();
    } catch (error) {
      (window as unknown as Record<string, unknown>).__petError = `throw: ${String(error)}`;
    } finally {
      if (id === gestureId) launchPending = false;
    }
  }

  function stepFlight(now: number) {
    if (!flight) return;
    const dt = Math.min(THROW_MAX_STEP_MS, Math.max(0, now - flight.at));
    const next = throwStep(flight, dt, flight.bounds);
    const { left, right, top, bottom } = next.hits;
    if (left || right || top || bottom) {
      flight.impactAt = now;
      // Squash along the struck axis. A grazing contact barely registers.
      flight.impact = Math.max(-1, Math.min(1, (
        (left || right ? Math.abs(flight.vx) : 0) -
        (top || bottom ? Math.abs(flight.vy) : 0)) / 1100));
      if ((left || right) && Math.abs(next.vx) > 105 && next.vx * facing < 0) {
        flight.turnAt = now;
        flight.turnTo = next.vx > 0 ? 1 : -1;
      }
    }
    if (now - flight.turnAt >= TURN_MS / 2) facing = flight.turnTo;
    // The nose follows the arc. Ease through a rebound so a change in
    // velocity can never flip the whole silhouette in a single frame.
    const aim = throwTilt(next.vx) * 0.26 + facing * throwTilt(next.vy) * 0.49;
    flight.angle += (aim - flight.angle) * (1 - Math.exp(-dt / 78));
    flight.elapsed += dt;
    if (now - flight.turnAt < TURN_MS) flight.phase = 0;
    else if (flight.elapsed > REACH_MS) {
      // Finish the final tail cycle at the same pose the landing starts on.
      const remaining = Math.log(next.speed / THROW_STOP_SPEED) / -Math.log(THROW_FRICTION_PER_FRAME) * THROW_STEP_MS;
      if (remaining < 720) flight.phase += (16 - flight.phase % 16) * dt / Math.max(dt, remaining + dt, 1);
      else flight.phase += dt * (0.014 + Math.min(1, next.speed / 1300) * 0.012);
    }
    const { scale, visual } = flight;
    void window.api.moveWindowTo(next.x * scale, next.y * scale, visual)
      ?.catch(error => console.error('[lite-app] flight:', error));
    if (next.settled) {
      flight = null;
      landedAt = now;
      nextWalk = Math.max(nextWalk, now + 900);
    } else {
      Object.assign(flight, { x: next.x, y: next.y, vx: next.vx, vy: next.vy, at: now });
    }
  }

  function leanForFlight(state: string, centerX: number, centerY: number, mirrored: boolean) {
    if (state !== 'thrown' || !flight) return;
    ctx.translate(centerX, centerY);
    ctx.rotate(flight.angle * (mirrored ? -1 : 1));
    ctx.translate(-centerX, -centerY);
  }

  function activity() {
    activeAction = null;
    nextSleep = performance.now() + 90_000;
    sleepUntil = 0;
    dream.hidden = true;
    nextDreamAt = 0;
    dreamUntil = 0;
    hideSign();
    if (walkUntil) stopWalking();
    // A treat that is halfway down the throat still counts: the needs were
    // consumed when it was picked, so the animation is only dropped here.
    if (eating) finishEating(true);
    if (tray) tray = null;
    // The caller is about to set `activeAction`: the pose has to start now, not at
    // the next backstop, or a pet that was asleep would answer the touch late.
    scheduleFrame();
  }

  /**
   * Bubble priorities (B19): a Karina message / the reminder sign outranks a
   * reminder, which outranks a direct interaction, which outranks ambient
   * chatter. Ambient lines are dropped while anything is showing; lower
   * lines never overwrite a higher one (a shy or level-up line, spoken at
   * reminder priority, survives the tap line that follows it); and a bubble
   * never stacks on the sign — only a message-priority line may replace it.
   * Returns whether the line was shown, so callers can avoid consuming a
   * timer or a once-only flag for a line nobody saw.
   */
  const SAY_AMBIENT = 0;
  const SAY_INTERACTION = 1;
  const SAY_REMINDER = 2;
  const SAY_MESSAGE = 3;
  let speechPriority = -1;
  let speechUntil = 0;
  function speechBusy(now = performance.now()) {
    return !speech.hidden && now < speechUntil;
  }
  function say(line: string, duration = 3600, signStyle = false, priority = SAY_INTERACTION): boolean {
    const now = performance.now();
    if (signVisible() && priority < SAY_MESSAGE) return false;
    if (speechBusy(now)) {
      if (priority === SAY_AMBIENT) return false;
      if (priority < speechPriority) return false;
    }
    if (priority >= SAY_MESSAGE) hideSign();
    if (speechTimer !== null) window.clearTimeout(speechTimer);
    speech.classList?.toggle('sign', signStyle);
    speech.classList?.remove('clickable');
    speech.textContent = line;
    speech.hidden = false;
    speechPriority = priority;
    speechUntil = now + duration;
    speechTimer = window.setTimeout(() => {
      speech.hidden = true; speechTimer = null; speechPriority = -1; speechUntil = 0;
    }, duration);
    return true;
  }

  /**
   * The unified announce gate (B7): while she is hidden (menu / fullscreen),
   * being dragged, asleep, or holding up the reminder sign, announcements
   * defer instead of firing into the void — and deferring must not consume
   * the timer, the message, or the once-only flag behind them. Descending,
   * flying and a reminder trip count as busy for the same reason.
   */
  function announceBlocked() {
    return petHidden || (document as unknown as { hidden?: boolean }).hidden === true || dragging || descending ||
      !!flight || launchPending || reminderRunning || signVisible() ||
      sleepUntil > performance.now() || groundAct === 'sleep';
  }
  /** Gate, plus a higher-priority bubble already showing (B19): a reminder
   *  defers behind a Karina message instead of being dropped by it. */
  function announceBlockedFor(priority: number) {
    return announceBlocked() || (speechBusy() && speechPriority > priority);
  }
  /**
   * Run `announce` once the gate opens, re-checking at fire time rather than
   * trusting the moment it was queued. Bounded so a stale cheer does not
   * land minutes later; messages pass a generous bound and are not dropped.
   */
  function deferAnnounce(announce: () => void, maxWaitMs = 120_000) {
    const deadline = Date.now() + maxWaitMs;
    const attempt = () => {
      if (!announceBlocked()) { announce(); return; }
      if (Date.now() >= deadline) return;
      window.setTimeout(attempt, 2000);
    };
    window.setTimeout(attempt, 2000);
  }

  // ---------- Karina's own lines ----------
  // Occasionally the pet answers in character instead of with the stock line:
  // Yunny's music (Jay Chou, G-DRAGON / BIGBANG, aespa) is the shared joke.
  // Hardcoded Chinese on purpose — these are one person's lines, not UI text,
  // so they stay out of the dictionaries.
  const KARINA_LINES = [
    '摸头可以，先说好今晚听 Jay 还是 GD？',
    '呼噜噜……这手法，不愧是听《晴天》长大的手。',
    '再摸下去，我要哼 BIGBANG 了哦。',
    'aespa 新歌听了吗？没听不许摸。',
    '嘿嘿，柳智敏同款摸头服务，限量供应。',
    '你这手速，抢 aespa 专辑肯定行。',
    'GD 都说好摸，你继续。',
    '摸吧摸吧，反正我也跑不过你的鼠标。',
  ];
  const KARINA_HOUR_LINES = [
    '{h} 点啦，Jay 的歌也该切下一首了。',
    '{h} 点整，GD 说该休息一下眼睛了。',
    '{h} 点啦，aespa 都下班了，你也歇会儿。',
  ];

  /** A Karina-flavoured line `chance` of the time, else null (keep the stock line). */
  function karinaLine(chance: number, pool: string[] = KARINA_LINES): string | null {
    // The lines are Chinese; an English UI keeps the stock dictionary lines.
    if (liteCurrentLocale() !== 'zh' || Math.random() >= chance) return null;
    return pool[Math.floor(Math.random() * pool.length)];
  }

  const KARINA_CHEER_LINES = [
    '这手速！Jay 的《双截棍》都没你快。',
    '敲这么快，GD 都要给你打拍子了。',
    'aespa 在旁边给你应援，继续继续！',
    '键盘要冒烟啦，歇一秒再冲。',
    '这效率，柳智敏看了都要点赞。',
  ];

  /** A line for whatever was just dropped on her, by file type. */
  function karinaFileLine(names: string[]): string | null {
    const ext = (names[0] ?? '').split('.').pop()?.toLowerCase() ?? '';
    if (['ppt', 'pptx', 'doc', 'docx', 'pdf', 'xls', 'xlsx', 'txt', 'md'].includes(ext)) {
      return '课件收到，又要学习啦，加油！';
    }
    if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp'].includes(ext)) return '好图，收下啦！';
    if (['zip', 'rar', '7z', 'tar', 'gz'].includes(ext)) return '压缩包？里面藏了什么好东西。';
    if (['mp3', 'flac', 'wav', 'm4a', 'ogg'].includes(ext)) return '新歌？等下放给我听听。';
    if (['mp4', 'mkv', 'mov', 'avi', 'webm'].includes(ext)) return '视频收到，找个时间一起看。';
    if (['exe', 'msi', 'bat', 'ps1'].includes(ext)) return '程序文件我可不敢乱碰，交给 Karina 检查。';
    return null;
  }

  /**
   * How asleep she is on her edge late at night: 0 before 23:30, ramping
   * to 1 by midnight, staying asleep until 05:00. The sleep nudge still
   * fires on its own schedule; this only slows her breathing and brings
   * out the Zzz bubble once the nudge has had its say.
   */
  function lateNightSleepiness(): number {
    const now = new Date();
    const minutes = now.getHours() * 60 + now.getMinutes();
    if (minutes >= 23 * 60 + 30) return Math.min(1, (minutes - (23 * 60 + 30)) / 30);
    if (minutes < 5 * 60) return 1;
    return 0;
  }

  // ---------- the reminder sign ----------
  // A reminder is announced with a card above the pet rather than a speech
  // bubble: it holds a whole sentence, and it stays up until the user
  // acknowledges it by touching the pet (or after SIGN_HOLD_MS).
  const SIGN_HOLD_MS = 25_000;

  function hideSign() {
    if (signTimer !== null) { window.clearTimeout(signTimer); signTimer = null; }
    if (sign && !sign.hidden) sign.hidden = true;
  }

  function showSign(text: string) {
    cancelShy();
    // Without the element (a trimmed page) the line still has to reach the user.
    if (!sign) { say(liteT('lite.pet.reminder', { text }), 8000, false, SAY_MESSAGE); return; }
    speech.hidden = true;
    speechPriority = -1;
    speechUntil = 0;
    sign.textContent = liteT('lite.pet.reminder', { text });
    sign.hidden = false;
    if (signTimer !== null) window.clearTimeout(signTimer);
    signTimer = window.setTimeout(() => { sign.hidden = true; signTimer = null; }, SIGN_HOLD_MS);
  }

  // ---------- where on the pet a pointer landed ----------
  // The head band is the same one the original petting check used: the body
  // starts slightly before the halfway line so a stroke that drifts across the
  // boundary keeps counting as one stroke rather than restarting.
  const HEAD_BOTTOM = 0.55;
  const BODY_TOP = 0.45;

  function regionAt(x: number, y: number): PetRegion | null {
    if (!hit(x, y)) return null;
    if (x < visibleRect.x + visibleRect.w * 0.1 || x > visibleRect.x + visibleRect.w * 0.9) {
      // The edges are tail / whiskers: touchable, but not strokeable.
      return y <= visibleRect.y + visibleRect.h * HEAD_BOTTOM ? null : 'body';
    }
    if (y <= visibleRect.y + visibleRect.h * HEAD_BOTTOM) return 'head';
    return y >= visibleRect.y + visibleRect.h * BODY_TOP ? 'body' : null;
  }

  function showHearts(big = false) {
    hearts.textContent = big ? '♥ ★ ♥ ★' : '♥ ♥';
    hearts.classList?.toggle('big', big);
    hearts.style.left = `${Math.min(245, visibleRect.x + visibleRect.w * 0.67)}px`;
    hearts.style.top = `${Math.max(35, visibleRect.y)}px`;
    hearts.hidden = false;
    hearts.style.animation = 'none';
    void hearts.offsetWidth;
    hearts.style.animation = '';
    if (heartsTimer !== null) window.clearTimeout(heartsTimer);
    heartsTimer = window.setTimeout(() => { hearts.hidden = true; heartsTimer = null; }, 1300);
  }

  // ---------- shy hide ----------
  const SHY_LINES = [
    '别摸啦……害羞了，先躲一下。',
    '呜……要被摸秃了',
    '再摸我要收费了哦',
    '耳朵都要被摸热了……',
  ];

  /** Is a shy hide playing at `now` (and not past its own end)? */
  function shyActive(now = performance.now()) {
    return !!shy && now - shy.startedAt < LITE_SHY_TOTAL_MS;
  }

  /**
   * End a shy hide at once, fully restored. Every state change that moves
   * her or claims her attention calls this — crawl/follow, drag, weather,
   * a Karina message or sign, descent, fullscreen/hide, sleep, an edge
   * change or a ground transition — so the clip never plays against a
   * frame she has already left.
   */
  function cancelShy() {
    shy = null;
  }

  /** Start a shy hide wherever she currently is. */
  function startShy(now: number) {
    const mode: LiteShyMode = shyContext;
    shy = { mode, startedAt: now, shiverUntil: 0, earTaps: 0 };
    const line = SHY_LINES[shyLineIndex % SHY_LINES.length];
    shyLineIndex++;
    say(line, 3400, false, SAY_REMINDER);
    scheduleFrame();
  }

  // ---------- Karina smart lines ----------
  /**
   * Karina writes a batch of contextual lines (his day, his songs) to
   * `smart-lines.json` a few times a day; the pet draws from it locally
   * — proactively every few minutes, and on pats — instead of asking
   * per gesture. A missing / malformed / stale (>48 h) batch is simply
   * no batch: the fixed pool speaks and nothing errors. Lines are
   * drawn without repeating until the matching pool is exhausted, then
   * that pool reshuffles.
   */
  let smartLines: KarinaSmartLine[] = [];
  let smartLinesBatch = '';
  const smartUsed = new Set<number>();
  let nextSmartLoadAt = 0;
  let nextSmartAt = performance.now() + (4 + Math.random() * 3) * 60_000;
  /** Yunny has been away >30 min (Rust idle-check): chat less often. */
  let userLongIdle = false;

  async function loadSmartLines() {
    const now = Date.now();
    if (performance.now() < nextSmartLoadAt) return;
    nextSmartLoadAt = performance.now() + 10 * 60_000;
    let batch: KarinaSmartLines | null = null;
    try {
      batch = await window.api.karinaSmartLines?.() ?? null;
    } catch {
      batch = null; // older backend: fixed pool only
    }
    const generatedAt = batch?.generated_at ?? '';
    const generatedMs = generatedAt ? Date.parse(generatedAt) : NaN;
    const fresh = Number.isFinite(generatedMs)
      && now - generatedMs <= 48 * 60 * 60_000
      && generatedMs - now <= 60 * 60_000;
    const lines = fresh && Array.isArray(batch?.lines)
      ? batch.lines.filter(line => line && typeof line.text === 'string' && line.text.trim())
      : [];
    if (generatedAt !== smartLinesBatch || lines.length !== smartLines.length) {
      smartLinesBatch = generatedAt;
      smartUsed.clear();
    }
    smartLines = lines;
  }

  /**
   * Draw one smart line for `kind` (or 'any'), honouring its hour window
   * and the no-repeat deck. Null when the batch has nothing for this
   * gesture right now — the caller falls back to the fixed pool.
   */
  function drawSmartLine(kind: KarinaSmartLine['kind']): string | null {
    if (!config || config.karinaSmartReply === false || !smartLines.length) return null;
    const hour = new Date().getHours();
    const candidates = smartLines
      .map((line, index) => ({ line, index }))
      .filter(({ line }) => (line.kind === kind || line.kind === 'any')
        && (!Array.isArray(line.hours)
          || (line.hours[0] <= hour && hour < line.hours[1])));
    if (!candidates.length) return null;
    let fresh = candidates.filter(({ index }) => !smartUsed.has(index));
    if (!fresh.length) {
      // Pool exhausted: reshuffle this pool for a new round.
      candidates.forEach(({ index }) => smartUsed.delete(index));
      fresh = candidates;
    }
    const picked = fresh[Math.floor(Math.random() * fresh.length)];
    smartUsed.add(picked.index);
    return picked.line.text.trim().slice(0, 60);
  }

  /**
   * Proactive smart chatter: daytime (8:00-23:30), ground or perched,
   * never while busy (drag / weather / descent / hidden / asleep /
   * bubble showing). Every 4-7 minutes, ~20 while Yunny is long idle.
   * Ambient priority: messages and reminders always outrank it.
   */
  function checkSmartLine() {
    void loadSmartLines();
    const now = performance.now();
    if (now < nextSmartAt) return;
    if (!config || config.karinaSmartReply === false) {
      nextSmartAt = now + 4 * 60_000;
      return;
    }
    const date = new Date();
    const minutes = date.getHours() * 60 + date.getMinutes();
    if (minutes < 8 * 60 || minutes >= 23 * 60 + 30) {
      nextSmartAt = now + 30 * 60_000; // night: let him be
      return;
    }
    if (pressed || dragging || descending || flight || launchPending
      || reminderRunning || tray || toy || eating || weather || shyActive(now)
      || perchMoving || previewEdge || announceBlocked() || speechBusy(now)) {
      nextSmartAt = now + 60_000; // busy: try again in a minute
      return;
    }
    const line = drawSmartLine('proactive');
    if (!line) {
      nextSmartAt = now + 2 * 60_000; // no batch yet: check back soon
      return;
    }
    if (!say(line, 5200, false, SAY_AMBIENT)) {
      nextSmartAt = now + 60_000;
      return;
    }
    nextSmartAt = now + (userLongIdle
      ? 18 + Math.random() * 4
      : 4 + Math.random() * 3) * 60_000;
  }

  // ---------- blinking ----------
  /**
   * Which idle column to draw. Only the resting pose blinks: while the pet
   * walks, sleeps or plays an action its eyes are part of that pose, and a blink
   * is scheduled from wherever it settles down again instead of piling up.
   */
  function blinkColumn(now: number, state: string, acting: boolean): number {
    const resting = state === 'idle' && !acting;
    if (!resting) {
      if (nextBlinkAt < now) nextBlinkAt = now + 1500;
      return 0;
    }
    if (!nextBlinkAt) nextBlinkAt = now + 2200 + Math.random() * 1800;
    if (now >= nextBlinkAt) {
      blinkUntil = now + BLINK_MS;
      nextBlinkAt = now + BLINK_GAP_MS + Math.random() * BLINK_JITTER_MS;
    }
    if (now >= blinkUntil) return 0;
    const t = now - (blinkUntil - BLINK_MS);
    return t < 20 ? 1 : t < 42 ? 2 : t < 102 ? 3 : t < 142 ? 2 : 1;
  }

  // ---------- software updates ----------
  // The pet is the messenger; the check itself and the buttons live in
  // src-tauri/src/updater.rs and the settings panel. Only status *changes* are
  // announced — a download emits a progress event per chunk.
  let announcedUpdate: UpdateState['status'] | null = null;

  function announceUpdate(state: UpdateState) {
    if (state.status === announcedUpdate) return;
    const version = state.version ?? '';
    const line = state.status === 'available' && version
      ? liteT(state.autoDownload ? 'update.available' : 'update.availableManual', { v: version })
      : state.status === 'downloaded' && version
        ? liteT('update.downloadedNotice', { v: version }) : null;
    if (!line) { announcedUpdate = state.status; return; }
    // Behind the gate the notice waits and the status stays unconsumed, so
    // a later snapshot (or the deferred retry) can still announce it.
    if (announceBlockedFor(SAY_REMINDER)) {
      deferAnnounce(() => announceUpdate(state), 10 * 60_000);
      return;
    }
    announcedUpdate = state.status;
    say(line, 5200, false, SAY_REMINDER);
  }

  async function checkForUpdates() {
    try {
      const state = await window.api.updateCheck();
      announceUpdate(state);
      // Auto-download follows the check, so the pet can hand over the "ready"
      // notice instead of making the user press a second button. A stale result
      // means the network is down — downloading it would only fail loudly.
      if (state.status === 'available' && state.autoDownload && !state.stale) {
        announceUpdate(await window.api.updateDownload());
      }
    } catch (error) {
      // Offline or rate-limited: stay quiet, the settings panel can retry.
      console.error('[lite-app] update check:', error);
    }
  }

  function startAction(kind: PetAction, now: number) {
    const action = { kind, started: now, duration: actionMs[kind] / gaitRate(config?.animSpeed) };
    activeAction = action;
    if (config?.skin === 'custom' || config?.skin === 'pack') return;
    const image = actionImage(kind);
    if (!image.complete) {
      image.onload = () => {
        // A cold decode must not skip the wind-up or revive an interrupted clip.
        if (activeAction === action) action.started = performance.now();
        scheduleFrame();
      };
    }
  }

  function actionImage(kind: PetAction) {
    if (clip?.kind !== kind) clip = { kind, image: artwork('bulu-' + kind + '.webp') };
    return clip.image;
  }

  function playAction(name: string) {
    if (!config || pressed || dragging || reminderRunning || flight || launchPending ||
        !Object.prototype.hasOwnProperty.call(actionMs, name)) return;
    cancelShy();
    const kind = name as PetAction;
    activity();
    clickUntil = 0;
    if (!speechBusy() || speechPriority < SAY_REMINDER) speech.hidden = true;
    startAction(kind, performance.now());
  }

  function resetPetting() {
    pettingDistance = 0;
    pettingTurns = 0;
    pettingDirection = 0;
    pettingLastX = null;
    pettingRegion = null;
  }

  /**
   * A back-and-forth stroke over the pet. The head and the body answer
   * differently — a stroked head just melts, a stroked back makes the pet settle
   * down and groom itself — so the straight-line distance and the number of
   * direction changes are tracked per region.
   */
  function petStrokeMove(x: number, y: number, buttons: number) {
    const now = performance.now();
    const region = buttons || pressed || dragging || flight || launchPending || reminderRunning || tray || shyActive(now) || now < pettingCooldownUntil
      ? null
      : regionAt(x, y);
    if (!region) {
      resetPetting();
      return;
    }
    // Crossing from the head to the back restarts the count instead of adding a
    // second, unrelated stroke to the first one.
    if (pettingRegion && pettingRegion !== region) resetPetting();
    pettingRegion = region;
    if (now - pettingLastAt > 900) resetPetting();
    if (pettingLastX !== null) {
      const dx = x - pettingLastX;
      if (Math.abs(dx) >= 2 && Math.abs(dx) <= 40) {
        const direction = Math.sign(dx);
        if (pettingDirection && direction !== pettingDirection && pettingDistance >= 12) pettingTurns++;
        pettingDirection = direction;
        pettingDistance += Math.abs(dx);
      }
    }
    pettingLastX = x;
    pettingLastAt = now;
    if (pettingDistance < 55 || pettingTurns < 1) return;
    const stroked = region;
    resetPetting();
    pettingCooldownUntil = now + 3200;
    activity();
    clickUntil = now + 900;
    showHearts();
    markActiveDay();
    awardAffinity(stroked === 'head' ? 'petHead' : 'petBody');
    if (stroked === 'head') {
      say(drawSmartLine('pet') ?? karinaLine(0.3) ?? liteT('lite.pet.petting'), 2000);
    } else {
      // A groomed back reads as "that was good": the pet answers by grooming.
      playAction('groom');
      // After the action, because starting one clears whatever bubble was up.
      say(drawSmartLine('pet') ?? karinaLine(0.3) ?? liteT('lite.pet.purring'), 2200);
    }
    bumpAchievement('pets');
    settleAchievements();
  }

  /**
   * Run the pet to the middle of its screen. Shared by the standing reminder and
   * the user's own reminders — both need the pet to come over and be noticed.
   * A press or a new call cancels it mid-flight; the result says whether this run
   * was the one that arrived.
   */
  async function walkToCenter(): Promise<boolean> {
    const runId = ++reminderRunId;
    try {
      const [start, target] = await Promise.all([
        window.api.getWindowPosition(), window.api.getWindowCenterTarget(motionBox()),
      ]);
      if (runId !== reminderRunId) return false;
      facing = target[0] < start[0] ? -1 : 1;
      const distance = Math.hypot(target[0] - start[0], target[1] - start[1]);
      const duration = Math.max(450, Math.min(2600, distance / 550 * 1000));
      const began = performance.now();
      while (runId === reminderRunId && !pressed && !dragging) {
        const fraction = Math.min(1, (performance.now() - began) / duration);
        const eased = 1 - (1 - fraction) ** 2;
        await window.api.moveWindowTo(
          start[0] + (target[0] - start[0]) * eased,
          start[1] + (target[1] - start[1]) * eased,
          motionBox(),
        );
        if (fraction >= 1) break;
        await new Promise(resolve => window.setTimeout(resolve, 32));
      }
    } catch (error) {
      (window as unknown as Record<string, unknown>).__petError = `walk to center: ${String(error)}`;
      if (runId === reminderRunId) window.api.resetPosition();
    }
    return runId === reminderRunId;
  }

  async function runStandReminder() {
    if (reminderRunning || pressed || dragging || config?.standReminderEnabled === false) return;
    reminderRunning = true;
    cancelShy();
    perchEdge = null;
    clickUntil = 0;
    activity();
    let arrived = false;
    try {
      arrived = await walkToCenter();
    } finally {
      reminderRunning = false;
      // Being picked up cancels the walk, and the newer interaction owns the
      // bubble: saying "stand up" to someone holding the pet reads as a bug.
      if (!arrived) return;
      clickUntil = performance.now() + 1100;
      say(liteT('lite.pet.standReminder'), 6500, false, SAY_REMINDER);
      bumpDaily('stand', true);
      bumpAchievement('healths');
      settleAchievements();
    }
  }

  /** Bring the pet over and hold up the reminder until the user touches it. */
  async function runReminder(text: string) {
    if (reminderRunning) return;
    reminderRunning = true;
    cancelShy();
    perchEdge = null;
    clickUntil = 0;
    activity();
    try {
      await walkToCenter();
    } finally {
      reminderRunning = false;
      clickUntil = performance.now() + 900;
      // Shown even when the walk was interrupted: the reminder has already been
      // taken out of the config, and touching the pet is how it is acknowledged.
      showSign(text);
    }
  }

  function checkStandReminder() {
    if (!config || config.standReminderEnabled === false || !nextReminderAt || Date.now() < nextReminderAt) return;
    // Behind the gate the timer stays due; it is not consumed unseen.
    if (pressed || announceBlockedFor(SAY_REMINDER)) return;
    const minutes = Math.max(1, Math.min(240, Number(config.standReminderMinutes) || 5));
    nextReminderAt = Date.now() + minutes * 60_000;
    void runStandReminder();
  }

  function checkHourlyChime() {
    if (!config || config.hourlyChime === false || !nextHourAt) return;
    const now = Date.now();
    if (now < nextHourAt) return;
    const overdue = now - nextHourAt;
    // Hidden / fullscreen / dragging / asleep / sign up: defer without
    // consuming the hour (activity() would wake her). Only a chime that
    // stayed blocked past its grace minute is dropped as missed.
    if ((pressed || announceBlockedFor(SAY_REMINDER)) && overdue <= 60_000) return;
    nextHourAt = litePetNextLocalHour(now);
    if (overdue > 60_000 || pressed || announceBlockedFor(SAY_REMINDER)) return;
    activity();
    clickUntil = performance.now() + 650;
    const hour = new Date(now).getHours();
    const karina = karinaLine(0.35, KARINA_HOUR_LINES)?.replace('{h}', String(hour));
    say(karina ?? liteT('lite.pet.hourlyChime', { h: hour }), 3200, false, SAY_REMINDER);
  }

  /**
   * Late-night sleep nudge: from 23:30 the pet yawns and suggests bed, at
   * most once every half hour, and stops after 01:00 — someone still up then
   * has heard it three times and does not need a metronome. Yunny falls
   * asleep slowly, so the nudge is gentle and never stacks with a drag or a
   * reminder.
   */
  function checkSleepNudge() {
    if (!config || pressed || tray || toy || eating) return;
    // The gate covers already-asleep (never wake her to tell her to sleep),
    // hidden, dragging and the sign; a weather line still showing is not
    // overridden either. Deferring consumes nothing: the half-hour stamp
    // is only taken once the nudge actually plays.
    if (announceBlockedFor(SAY_REMINDER)) return;
    if (weather && speechBusy()) return;
    const now = new Date();
    const minutes = now.getHours() * 60 + now.getMinutes();
    if (minutes < 23 * 60 + 30 && minutes >= 60) return;
    if (Date.now() - lastSleepNudgeAt < 30 * 60_000) return;
    lastSleepNudgeAt = Date.now();
    activity();
    clickUntil = performance.now() + 900;
    playAction('yawn');
    // After the action, because starting one clears whatever bubble was up.
    say('都这个点了……我先打个哈欠，你也准备睡吧，晚安要说到做到哦。', 6000, false, SAY_REMINDER);
  }

  const KARINA_HUM_LINES = [
    '哼哼……《晴天》的旋律又在脑子里转。',
    '窗外的麻雀，在电线杆上多嘴～就哼一句。',
    'BANG BANG BANG，心情要爆炸啦。',
    'aespa 的新歌，副歌我都会哼了。',
    '柳智敏同款哼歌服务，不收费。',
    'GD 的调调，学不来学不来。',
    'Jay 的歌听多了，走路都带节奏。',
  ];

  /** Occasionally hum to herself: at most hourly, daytime only, never busy. */
  function checkHum() {
    const now = performance.now();
    if (now < nextHumAt) return;
    const hour = new Date().getHours();
    if (hour < 8 || hour >= 23) { nextHumAt = now + 60 * 60_000; return; }
    if (!config || pressed || tray || toy || eating) return;
    if (announceBlocked() || speechBusy(now)) return;
    nextHumAt = now + 60 * 60_000;
    say(KARINA_HUM_LINES[Math.floor(Math.random() * KARINA_HUM_LINES.length)], 4200, false, SAY_AMBIENT);
  }

  /**
   * Messages Karina left in the inbox folder (new aespa / BIGBANG videos, class
   * reminders, …). Polled about every 20 s; the Rust side consumes the file on
   * read, so each message is announced once. Several at once queue up a bubble
   * apart instead of overwriting each other.
   */
  async function pollKarinaMessages() {
    const now = Date.now();
    if (now < nextKarinaPollAt) return;
    // The announce gate outranks bubbles; the file is consumed on read, so
    // simply do not read it yet — hidden, dragging, asleep or sign-showing
    // must not eat a message nobody saw.
    if (announceBlocked()) { nextKarinaPollAt = now + 3000; return; }
    nextKarinaPollAt = now + 20_000;
    let messages: KarinaMessage[] = [];
    try {
      messages = await window.api.karinaMessagesPoll?.() ?? [];
    } catch (error) {
      // An older backend without the command simply means no relay.
      console.error('[lite-app] karina messages:', error);
      return;
    }
    const fresh = (Array.isArray(messages) ? messages : [])
      .filter(message => message?.text && !seenKarinaIds.has(String(message.id ?? message.text)));
    fresh.forEach((message, index) => {
      seenKarinaIds.add(String(message.id ?? message.text));
      const announce = () => {
        // Queued messages re-check the gate at fire time: one that came due
        // during a drag / sleep / sign waits its turn instead of overriding
        // the sign or being dropped.
        if (announceBlocked()) {
          window.setTimeout(announce, 3000);
          return;
        }
        // A Karina message outranks hiding: she comes out to deliver it.
        cancelShy();
        activity();
        clickUntil = performance.now() + 900;
        if (message.outfit) {
          outfitName = String(message.outfit);
          void window.api.setConfig({ outfit: outfitName }).catch(() => {});
        }
        if (message.cheer) showHearts(true);
        const speak = () => {
          // The peek crawl takes a moment; if a drag (or sleep, or the
          // sign) started meanwhile, the line waits rather than fighting it.
          if (announceBlocked()) { window.setTimeout(speak, 3000); return; }
          say(String(message.text), 6500, message.sign === true, SAY_MESSAGE);
        };
        if (message.peek) {
          // Crawl to the bottom edge and peek over it first, then speak.
          cancelWeather();
          window.api.karinaPeek?.();
          window.setTimeout(speak, 1100);
        } else {
          speak();
        }
      };
      if (index === 0) announce();
      else window.setTimeout(announce, index * 7000);
    });
  }

  // ---------- weather moments ----------
  const WEATHER_LINES: Record<WeatherKind, string> = {
    rain: '长沙下雨啦，Yunny 出门记得带伞，我先撑我的小伞。',
    snow: '下雪啦！围巾戴好，Yunny 也多穿点。',
    wind: '好大的风——要被吹跑啦，抓住边框！',
    thunder: '打雷了！吓我一跳……躲一下躲一下。',
    sunny: '长沙今天出太阳，晒晒我，毛都蓬松了。',
    cloudy: '多云天，云飘过来陪我趴一会儿。',
  };

  /** The pose a weather moment wants, or null to keep the current one. */
  function weatherPoseName(now: number): string | null {
    if (!weather) return null;
    if (weather.kind === 'thunder') {
      // Startled for the first flashes, then umbrella up for the rain.
      return now - weather.startedAt < 11_000 ? 'scared' : 'outfit-umbrella-idle';
    }
    if (weather.kind === 'rain') return 'outfit-umbrella-idle';
    if (weather.kind === 'snow') return 'outfit-scarf-idle';
    return null;
  }

  /**
   * End a weather moment that is actually playing (or still starting):
   * the cloud and its particles go, the outfit pose goes with them, and
   * the in-flight start is invalidated by the epoch bump. Dragging her
   * (above all to an edge to snap-perch), a peek announcement, a descent
   * and sleep all outrank a playing moment.
   *
   * With nothing playing this is a no-op and the epoch does NOT move:
   * a pending startup / long-idle moment is owed until it has played
   * once, and a stray cancel (a drag before it ever started, arriving
   * on an edge) must not kill it. It waits for a playable position.
   */
  function cancelWeather() {
    if (!weather && !weatherStartInFlight) return;
    weatherEpoch++;
    weather = null;
    setWeatherHold(false);
    wctx?.clearRect(0, 0, 300, 300);
    schedulePendingWeather();
  }

  /**
   * Tell Rust a weather moment is playing so she stays where she is until
   * it finishes （天气播完她再爬过去）: no crawling to a newly focused
   * window, no edge change, no ground stroll mid-moment, and the follow
   * she owes happens the moment it ends. Deduped, so the many cancel
   * paths that fire with no moment playing send nothing. The Rust side
   * also expires the hold on its own, so a reload can never strand her.
   */
  let weatherHoldSent = false;
  function setWeatherHold(active: boolean) {
    if (weatherHoldSent === active) return;
    weatherHoldSent = active;
    window.api.karinaWeatherActive?.(active);
  }

  /**
   * Places a weather moment does not fit: draped over a side or bottom
   * edge (window, screen or taskbar), sitting
   * or sleeping on the ground, or crawling to an edge. The outfit pose is
   * anchored by her feet while a perch pose is anchored on the edge, so
   * weather there left her standing half in, half out of the frame,
   * frozen for the whole moment because the perch state machine already
   * considered her settled. Standing/walking on a ground plane and
   * draping over a top edge are fine: pose and cloud both fit.
   */
  function weatherBlockedByPerch() {
    return perchMoving !== 0 || taskbarSit
      || perchEdge === 'left' || perchEdge === 'right' || perchEdge === 'bottom'
      || groundAct === 'sit' || groundAct === 'sleep';
  }

  /** Re-check a pending startup / idle moment shortly; one timer at a time. */
  function schedulePendingWeather(delay = 5000) {
    if (!startupWeatherPending && !idleWeatherPending) return;
    const dueAt = performance.now() + delay;
    // One timer at a time, but a sooner re-check (she just landed
    // somewhere weather fits) replaces a later one.
    if (weatherRetryTimer !== null && weatherRetryDueAt <= dueAt &&
        weatherRetryDueAt > performance.now()) return;
    if (weatherRetryTimer !== null) window.clearTimeout(weatherRetryTimer);
    const token = ++weatherRetryToken;
    weatherRetryDueAt = dueAt;
    weatherRetryTimer = window.setTimeout(() => {
      if (token !== weatherRetryToken) return;
      weatherRetryTimer = null;
      if (startupWeatherPending) void startWeather('startup');
      else if (idleWeatherPending) void startWeather('idle');
    }, delay);
  }

  /**
   * Start a weather moment if she is free to enjoy it. Both triggers are
   * owed once: blocked by a perch (or a drag, a meal, sleep, hiding) the
   * moment stays pending and retries until she is somewhere it fits —
   * blocked attempts never count against it — then plays exactly once.
   */
  async function startWeather(source: 'startup' | 'idle') {
    if (source === 'startup') startupWeatherPending = true;
    else idleWeatherPending = true;
    if (weather || weatherStartInFlight) { schedulePendingWeather(); return; }
    if (!config || pressed || dragging || descending || reminderRunning || flight || launchPending ||
        tray || toy || eating || petHidden || (document as unknown as { hidden?: boolean }).hidden === true ||
        sleepUntil > performance.now() || weatherBlockedByPerch()) {
      schedulePendingWeather();
      return;
    }
    const epoch = weatherEpoch;
    weatherStartInFlight = true;
    let kind: WeatherKind = 'cloudy';
    let temp: number | null = null;
    try {
      const result = await window.api.karinaWeather?.();
      if (result?.condition) {
        kind = result.condition;
        temp = typeof result.temp_c === 'number' ? result.temp_c : null;
      }
    } catch (error) {
      // An older backend without the command: a passing cloud still works.
      console.error('[lite-app] karina weather:', error);
    } finally {
      weatherStartInFlight = false;
    }
    if (epoch !== weatherEpoch || weather || pressed || dragging || descending || reminderRunning || flight ||
        petHidden || (document as unknown as { hidden?: boolean }).hidden === true || weatherBlockedByPerch()) {
      // Cancelled or blocked while the backend answered: still owed.
      schedulePendingWeather();
      return;
    }
    if (source === 'startup') startupWeatherPending = false;
    else idleWeatherPending = false;
    // A weather moment outranks a shy hide: she comes out for the cloud.
    cancelShy();
    const now = performance.now();
    weather = {
      kind, startedAt: now, until: now + 65_000 + Math.random() * 25_000,
      lastAt: now, particles: [], spawnCarry: 0,
    };
    setWeatherHold(true);
    if (liteCurrentLocale() === 'zh' && !speechBusy(now) && !signVisible()) {
      const line = WEATHER_LINES[kind];
      say(temp !== null ? `${line}（现在 ${Math.round(temp)}°C）` : line, 6000, false, SAY_AMBIENT);
    }
    scheduleFrame();
  }

  /** Draw the cloud and its weather over her head; ends the moment on time. */
  function drawWeather(now: number) {
    // Expiry first, before every early return: a moment that ran out
    // while she was dragged / previewing / descending (or with no overlay
    // canvas at all) must still end and release the Rust hold, never
    // strand her frozen in place.
    if (weather && now >= weather.until) {
      weather = null;
      setWeatherHold(false);
      // A moment that played to the end satisfies both owed triggers.
      startupWeatherPending = false;
      idleWeatherPending = false;
      wctx?.clearRect(0, 0, 300, 300);
      return;
    }
    if (!wctx) return;
    wctx.clearRect(0, 0, 300, 300);
    if (!weather || dragging || previewEdge || descending) return;
    // Watchdog: however she got there, weather never plays while she is
    // draped on a side/bottom edge or sitting/sleeping it out. Crawling
    // is exempt — the cloud may trail her to a top edge or ground, and
    // arriving at a side/bottom edge cancels in the perch handler.
    if (!perchMoving && weatherBlockedByPerch()) { cancelWeather(); return; }
    const kind = weather.kind;
    const elapsed = (now - weather.startedAt) / 1000;
    const remain = (weather.until - now) / 1000;
    const fade = Math.min(1, elapsed / 1.5, remain / 4);
    const dt = Math.min(0.05, Math.max(0, (now - weather.lastAt) / 1000));
    weather.lastAt = now;
    // The cloud follows her head; perched on the bottom edge there is no
    // room above, so it slides to the side with space instead.
    let cx = visibleRect.x + visibleRect.w / 2;
    let cy = visibleRect.y - 26;
    if (cy < 36) {
      cy = 40;
      cx = visibleRect.x > 110 ? visibleRect.x - 6 : visibleRect.x + visibleRect.w + 6;
    }
    cx = Math.max(62, Math.min(238, cx)) + (kind === 'wind' ? Math.sin(now / 420) * 14 : Math.sin(now / 1600) * 4);
    cy += Math.sin(now / 1100) * 2.5;
    const g = wctx;
    g.save();
    g.globalAlpha = fade;
    if (kind === 'sunny') {
      // A little sun with slow rays and a warm halo instead of a cloud.
      const glow = g.createRadialGradient(cx, cy, 4, cx, cy, 52);
      glow.addColorStop(0, 'rgba(255,214,110,0.55)');
      glow.addColorStop(1, 'rgba(255,214,110,0)');
      g.fillStyle = glow;
      g.beginPath(); g.arc(cx, cy, 52, 0, Math.PI * 2); g.fill();
      g.strokeStyle = 'rgba(245,176,65,0.9)';
      g.lineWidth = 3;
      g.lineCap = 'round';
      for (let i = 0; i < 8; i++) {
        const angle = now / 4000 + i * Math.PI / 4;
        const r1 = 21, r2 = 27 + Math.sin(now / 500 + i) * 2.5;
        g.beginPath();
        g.moveTo(cx + Math.cos(angle) * r1, cy + Math.sin(angle) * r1);
        g.lineTo(cx + Math.cos(angle) * r2, cy + Math.sin(angle) * r2);
        g.stroke();
      }
      g.fillStyle = '#ffd66e';
      g.beginPath(); g.arc(cx, cy, 17, 0, Math.PI * 2); g.fill();
      g.fillStyle = '#ffe9a8';
      g.beginPath(); g.arc(cx - 4, cy - 4, 11, 0, Math.PI * 2); g.fill();
    } else {
      // The cloud: a cluster of soft ellipses, darker for rain/thunder.
      const dark = kind === 'rain' || kind === 'thunder';
      const puffs: Array<[number, number, number, number]> = [
        [-30, 4, 24, 13], [-12, -6, 27, 17], [10, -8, 29, 18], [30, 3, 23, 12], [0, 5, 34, 14],
      ];
      g.fillStyle = dark ? 'rgba(118,130,150,0.96)' : 'rgba(248,251,255,0.97)';
      for (const [dx, dy, rx, ry] of puffs) {
        g.beginPath(); g.ellipse(cx + dx, cy + dy, rx, ry, 0, 0, Math.PI * 2); g.fill();
      }
      g.fillStyle = dark ? 'rgba(150,162,182,0.9)' : 'rgba(255,255,255,0.95)';
      for (const [dx, dy, rx, ry] of puffs.slice(1, 4)) {
        g.beginPath(); g.ellipse(cx + dx - 3, cy + dy - 5, rx * 0.72, ry * 0.72, 0, 0, Math.PI * 2); g.fill();
      }
    }
    // Thunder flashes: a bolt under the cloud plus a brief white wash.
    if (kind === 'thunder') {
      const flashAt = [1.2, 4.5, 9, 26, 48];
      const flash = flashAt.reduce((best, at) => {
        const age = elapsed - at;
        return age >= 0 && age < 0.45 ? Math.max(best, 1 - age / 0.45) : best;
      }, 0);
      if (flash > 0) {
        g.fillStyle = `rgba(255,255,235,${0.35 * flash})`;
        g.fillRect(0, 0, 300, 300);
        g.fillStyle = `rgba(255,214,64,${0.95 * flash})`;
        g.beginPath();
        g.moveTo(cx + 4, cy + 12);
        g.lineTo(cx - 8, cy + 38);
        g.lineTo(cx + 1, cy + 38);
        g.lineTo(cx - 6, cy + 62);
        g.lineTo(cx + 12, cy + 32);
        g.lineTo(cx + 3, cy + 32);
        g.lineTo(cx + 13, cy + 12);
        g.closePath(); g.fill();
      }
    }
    // Particles, spawned under the cloud and kept to her patch of sky.
    const raining = kind === 'rain' || (kind === 'thunder' && elapsed > 9);
    const rate = raining ? 90 : kind === 'snow' ? 26 : kind === 'wind' ? 14 : 0;
    weather.spawnCarry += rate * dt;
    while (weather.spawnCarry >= 1 && weather.particles.length < 220) {
      weather.spawnCarry -= 1;
      const x = cx - 52 + Math.random() * 104;
      if (raining) {
        weather.particles.push({ x, y: cy + 12, vx: -26, vy: 215 + Math.random() * 70, size: 7 + Math.random() * 6, rot: 0, vr: 0 });
      } else if (kind === 'snow') {
        weather.particles.push({ x, y: cy + 12, vx: -8 + Math.random() * 16, vy: 26 + Math.random() * 22, size: 1.6 + Math.random() * 2.2, rot: Math.random() * 6.28, vr: (Math.random() - 0.5) * 2 });
      } else if (kind === 'wind') {
        weather.particles.push({ x: cx - 78, y: cy - 6 + Math.random() * 86, vx: 130 + Math.random() * 90, vy: -6 + Math.random() * 16, size: 3 + Math.random() * 3.5, rot: Math.random() * 6.28, vr: 3 + Math.random() * 5 });
      }
    }
    const floor = Math.min(296, visibleRect.y + visibleRect.h + 6);
    weather.particles = weather.particles.filter(p => {
      p.x += p.vx * dt + (kind === 'snow' ? Math.sin(now / 480 + p.rot * 4) * 14 * dt : 0);
      p.y += p.vy * dt;
      p.rot += p.vr * dt;
      return p.y < floor && p.x > -16 && p.x < 316;
    });
    for (const p of weather.particles) {
      if (raining) {
        g.strokeStyle = 'rgba(96,150,220,0.75)';
        g.lineWidth = 1.6;
        g.lineCap = 'round';
        g.beginPath();
        g.moveTo(p.x, p.y);
        g.lineTo(p.x - p.size * 0.22, p.y + p.size);
        g.stroke();
      } else if (kind === 'snow') {
        g.fillStyle = 'rgba(255,255,255,0.95)';
        g.beginPath(); g.arc(p.x, p.y, p.size, 0, Math.PI * 2); g.fill();
      } else if (kind === 'wind') {
        // A little leaf tumbling past on the gust.
        g.save();
        g.translate(p.x, p.y);
        g.rotate(p.rot);
        g.fillStyle = 'rgba(126,184,96,0.9)';
        g.beginPath(); g.ellipse(0, 0, p.size, p.size * 0.45, 0, 0, Math.PI * 2); g.fill();
        g.restore();
      }
    }
    // Wind streaks curling around the cloud.
    if (kind === 'wind') {
      g.strokeStyle = 'rgba(170,200,230,0.8)';
      g.lineWidth = 2;
      g.lineCap = 'round';
      for (let i = 0; i < 3; i++) {
        const y = cy - 12 + i * 17 + Math.sin(now / 300 + i * 2) * 3;
        const x = cx - 62 + ((now / 6 + i * 47) % 124);
        g.beginPath();
        g.moveTo(x, y);
        g.quadraticCurveTo(x + 16, y - 5, x + 32, y);
        g.stroke();
      }
    }
    g.restore();
    poseWake = Math.min(poseWake, now + 50);
  }

  // ---------- the user's own reminders ----------
  // A reminder that came due while the machine was asleep is dropped the same way
  // a missed hourly chime is: nobody wants yesterday's "take the cake out" now.
  const REMINDER_GRACE_MS = 10 * 60_000;

  // ---------- daily counters ----------
  // Clicks and health-plan completions, bucketed by local calendar day (see
  // lite-day.ts). The heatmap in Settings reads the very same buckets.
  const STATS_FLUSH_MS = 5000;
  /** More than the heatmap draws; older days are dropped so the config stays small. */
  const STATS_KEEP_DAYS = 400;
  /** How many days of affinity growth the history keeps (one point per day). */
  const AFFINITY_HISTORY_DAYS = 180;
  /** What each kind of interaction is worth. See lite-affinity.ts for the levels. */
  const AFFINITY_GAINS = { tap: 1, doubleTap: 2, petHead: 2, petBody: 3, fileDrop: 2, feed: 2, play: 1 } as const;

  /**
   * Count something for today.
   *
   * The day is looked up on every call rather than remembered, so a running pet
   * crosses midnight into a fresh bucket on its own — no timer, no date sync.
   */
  function bumpDaily(kind: keyof DailyStat, flushNow = false) {
    const day = liteDayKey();
    const entry = pendingStats[day] ?? (pendingStats[day] = {});
    entry[kind] = (Number(entry[kind]) || 0) + 1;
    const at = performance.now() + (flushNow ? 0 : STATS_FLUSH_MS);
    statsFlushAt = statsFlushAt ? Math.min(statsFlushAt, at) : at;
  }

  // ---------- achievements ----------
  /** Lower the next config write, and keep it on the same batching clock. */
  function markAchievementsDirty() {
    achievementsDirty = true;
    const at = performance.now() + STATS_FLUSH_MS;
    statsFlushAt = statsFlushAt ? Math.min(statsFlushAt, at) : at;
  }

  /** Raise one lifetime achievement counter (see AchievementCounter). */
  function bumpAchievement(counter: AchievementCounter, by = 1) {
    if (!config) return;
    achievements = achievementStateWithCounter(achievements, counter, by);
    markAchievementsDirty();
  }

  /**
   * The live context for an achievement check.
   *
   * The config trails this window by one batch, so the buffered clicks, the
   * score already handed out and the days added since the last write are folded
   * in here. Otherwise the hundredth click would not light its badge until the
   * next five-second flush.
   */
  function achievementNow(): AchievementContext {
    const cfg = config as AppConfig;
    const today = liteDayKey();
    const context = achievementContext(cfg, {
      clicks: clicksTotal >= 0 ? clicksTotal : Number(cfg.statsClicks) || 0,
      affinity: affinityTotal >= 0 ? affinityTotal : Number(cfg.affinity) || 0,
      days: new Set([...(cfg.statsDays ?? []), ...daysToAdd]).size,
      counters: achievements.counters,
    });
    const todayClicks = (Number(cfg.dailyStats?.[today]?.clicks) || 0) +
      (Number(pendingStats[today]?.clicks) || 0);
    context.bestDayClicks = Math.max(context.bestDayClicks, todayClicks);
    return context;
  }

  /**
   * Award every badge whose target is now met.
   *
   * Only the locked → unlocked edge is celebrated. `initial` is the one read at
   * startup: an existing user can meet a dozen thresholds retroactively, and
   * stacking a dozen speech bubbles would bury the pet under its own trophies —
   * one summary line is enough. Returns the ids earned, for tests and callers
   * that want to know.
   */
  /**
   * Announce a badge without stealing the line of the interaction that just
   * happened ("好舒服呀～" matters more than the trophy it earned). If the pet
   * is busy talking, the badge waits for the bubble to clear.
   */
  function announceAchievement(line: string) {
    if (!speechBusy() && !announceBlocked()) {
      say(line, 5600, false, SAY_REMINDER);
      return;
    }
    achievementQueue.push(line);
    if (achievementQueueTimer !== null) return;
    const flush = () => {
      achievementQueueTimer = null;
      if (!achievementQueue.length) return;
      if (speechBusy() || announceBlocked()) {
        achievementQueueTimer = window.setTimeout(flush, 1400);
        return;
      }
      say(achievementQueue.shift() as string, 5200, false, SAY_REMINDER);
      if (achievementQueue.length) achievementQueueTimer = window.setTimeout(flush, 1600);
    };
    achievementQueueTimer = window.setTimeout(flush, 1400);
  }

  function settleAchievements(initial = false, quiet = false): string[] {
    if (!config) return [];
    const fresh = achievementFresh(config, achievementNow(), achievements);
    if (!fresh.length) return [];
    achievements = achievementStateWithUnlocks(achievements, fresh.map(item => item.id), liteDayKey());
    markAchievementsDirty();
    if (initial) {
      // After the window has settled, and only if nothing else is speaking.
      window.setTimeout(() => {
        if (config) announceAchievement(liteT('lite.achievements.caughtUp', { n: fresh.length }));
      }, 3200);
    } else if (!quiet) {
      showHearts();
      announceAchievement(fresh.length === 1
        ? liteT('lite.achievements.unlocked', { name: liteT(fresh[0].nameKey) })
        : liteT('lite.achievements.unlockedMany', { n: fresh.length }));
    }
    return fresh.map(item => item.id);
  }

  /** Night-owl and early-bird badges are about when the tap happened. */
  function noteTapMoment() {
    const hour = new Date().getHours();
    if (hour < 5) bumpAchievement('nightTaps');
    else if (hour < 7) bumpAchievement('earlyTaps');
  }

  function showAffinityChip(gain: number) {
    if (!affinityChip) return;
    affinityChip.textContent = `+${gain} ❤️`;
    affinityChip.style.left = `${Math.min(232, visibleRect.x + visibleRect.w * 0.62)}px`;
    affinityChip.style.top = `${Math.max(18, visibleRect.y - 16)}px`;
    affinityChip.hidden = false;
    affinityChip.style.animation = 'none';
    void affinityChip.offsetWidth;
    affinityChip.style.animation = '';
    if (affinityChipTimer !== null) window.clearTimeout(affinityChipTimer);
    affinityChipTimer = window.setTimeout(() => { affinityChip.hidden = true; affinityChipTimer = null; }, 1100);
  }

  /**
   * Award affinity for touching the pet.
   *
   * The daily cap is the interesting part: the room left is measured against what
   * the config already holds *plus* what is still buffered, so a burst of clicks
   * inside one write window cannot slip past it. The first interaction of a day
   * pays extra and says so; crossing a level is the only other thing worth a
   * bubble, and everything else is just the small floating chip.
   */
  function awardAffinity(reason: keyof typeof AFFINITY_GAINS | 'firstHello', amount?: number, quiet = false) {
    if (!config) return 0;
    const today = liteDayKey();
    const earned = (Number(config.dailyStats?.[today]?.affinity) || 0) +
      (Number(pendingStats[today]?.affinity) || 0);
    // `amount` is how the care loop pays per treat rather than per interaction
    // kind: a can of food is worth more than a sip of milk.
    const wanted = amount ?? (reason === 'firstHello' ? AFFINITY_FIRST_HELLO : AFFINITY_GAINS[reason]);
    const gain = Math.min(wanted, Math.max(0, AFFINITY_DAILY_CAP - earned));
    if (gain <= 0) return 0;

    const entry = pendingStats[today] ?? (pendingStats[today] = {});
    entry.affinity = (Number(entry.affinity) || 0) + gain;
    const before = (affinityTotal < 0 ? 0 : affinityTotal);
    affinityTotal = Math.min(AFFINITY_MAX, before + gain);
    const landed = affinityTotal - before;
    if (landed <= 0) return 0;

    if (!quiet) showAffinityChip(landed);
    const levelBefore = affinityLevel(before);
    const levelAfter = affinityLevel(affinityTotal);
    if (reason === 'firstHello' && !quiet) {
      affinitySpokeAt = performance.now();
      say(liteT('affinity.gained', {
        n: landed, value: affinityTotal, level: affinityLevelName(levelAfter),
      }), 4200, false, SAY_REMINDER);
    }
    if (levelAfter > levelBefore && !quiet) {
      showHearts();
      const maxed = affinityTotal >= AFFINITY_MAX;
      affinitySpokeAt = performance.now();
      say(maxed
        ? liteT('affinity.maxed')
        : liteT('affinity.levelUp', { level: levelAfter + 1, name: affinityLevelName(levelAfter) }),
        6000, false, SAY_REMINDER);
    }
    statsFlushAt = statsFlushAt ? Math.min(statsFlushAt, performance.now() + STATS_FLUSH_MS) : performance.now() + STATS_FLUSH_MS;
    return landed;
  }

  /** The first interaction of the day is worth a hello. */
  function greetIfFirstToday(quiet = false) {
    if (!config) return;
    const today = liteDayKey();
    if ((config.statsDays ?? []).includes(today) || daysToAdd.has(today)) return;
    markActiveDay();
    awardAffinity('firstHello', undefined, quiet);
  }

  /** Remember that the pet was used today (drives "陪伴天数" and the hello bonus). */
  function markActiveDay() {
    daysToAdd.add(liteDayKey());
  }

  /**
   * Merge the buffered counters into the config and write them once.
   *
   * Everything the pet accumulates — the per-day buckets, the affinity score and
   * its one-point-per-day history, the lifetime click count, the days it was used
   * and the first day it was ever started — travels in a single patch, so a click
   * costs one config write at most every few seconds rather than one per event.
   */
  function flushStats() {
    if (!config) return;
    const days = Object.keys(pendingStats);
    if (!days.length && !daysToAdd.size && affinityTotal < 0 && !needsDirty && !achievementsDirty) return;
    const patch: Partial<AppConfig> = {};
    const merged: Record<string, DailyStat> = { ...(config.dailyStats ?? {}) };
    for (const day of days) {
      const target = merged[day] ?? (merged[day] = {});
      for (const [kind, value] of Object.entries(pendingStats[day])) {
        const key = kind as keyof DailyStat;
        target[key] = (Number(target[key]) || 0) + (Number(value) || 0);
      }
      delete pendingStats[day];
    }
    if (days.length) patch.dailyStats = liteDayPruneStats(merged, STATS_KEEP_DAYS);
    if (affinityTotal >= 0) {
      patch.affinity = affinityTotal;
      const history = (config.affinityHistory ?? []).filter(point => point?.date !== liteDayKey());
      history.push({ date: liteDayKey(), value: affinityTotal });
      // One point per day, oldest dropped: a growth curve, not a click log.
      patch.affinityHistory = history.slice(-AFFINITY_HISTORY_DAYS);
    }
    if (clicksTotal >= 0) patch.statsClicks = clicksTotal;
    // The pet is the only writer of its own needs, and it only writes them when
    // hunger has actually drifted (or a treat changed them), so this stays a
    // once-a-minute write rather than a per-frame one.
    if (needsDirty) {
      patch.petStats = { ...needs };
      needsDirty = false;
    }
    if (daysToAdd.size) {
      const known = new Set(config.statsDays ?? []);
      for (const day of daysToAdd) known.add(day);
      patch.statsDays = [...known].sort().slice(-STATS_KEEP_DAYS);
      daysToAdd.clear();
    }
    if (achievementsDirty) {
      // The whole shelf travels in one patch; the backend deep-merges the two
      // maps, so a badge earned in another window is never dropped.
      patch.achievements = {
        unlocked: { ...achievements.unlocked },
        counters: { ...achievements.counters },
      };
      achievementsDirty = false;
    }
    if (!config.statsFirstSeen) patch.statsFirstSeen = liteDayKey();
    void window.api.setConfig(patch)
      .catch(error => console.error('[lite-app] stats:', error));
  }

  // ---------- feeding and the cat teaser ----------
  /**
   * The pet owns two small loops here. Hunger drifts up while the app runs and a
   * treat takes it back down; the wand gives it something to jump at. Everything
   * that can be shared — the food table, the tray layout, the timelines — lives in
   * lite-care.ts so the settings panel prints exactly these numbers.
   *
   * A treat is only eaten when the pet is actually hungry, which is also what
   * keeps feeding from being a way to grind affection: only a handful land before
   * it is full again.
   */
  function markNeedsDirty(now: number) {
    needsDirty = true;
    const at = now + STATS_FLUSH_MS;
    statsFlushAt = statsFlushAt ? Math.min(statsFlushAt, at) : at;
  }

  /** One whole minute of hunger at a time, so the number creeps instead of jumping. */
  function driftHunger(now: number) {
    if (!needsSeeded) return;
    if (!hungerAt) { hungerAt = now; return; }
    const minutes = (now - hungerAt) / 60_000;
    if (minutes < 1) return;
    hungerAt = now;
    needs.hunger = careAdvanceHunger(needs.hunger, minutes);
    markNeedsDirty(now);
  }

  /** Show the tray above the pet's head. */
  function openTray() {
    cancelShy();
    if (!config || pressed || dragging || reminderRunning || eating || toy) return;
    activity();
    // A treat is also how you wake a sleeping cat up.
    sleepUntil = 0;
    nextSleep = performance.now() + 120_000;
    tray = { openedAt: performance.now() };
    say(liteT('lite.care.trayHint'), CARE_TRAY_LIFETIME_MS);
  }

  /** Eat one treat: it falls from the tray to the pet's paws, then disappears. */
  function startEating(food: CareFood) {
    if (!config || eating) return;
    cancelShy();
    const now = performance.now();
    if (!careWillEat(needs.hunger)) {
      activity();
      say(liteT('lite.care.full'), 2600);
      return;
    }
    const slot = careTraySlots().find(item => item.food.id === food.id);
    const from = slot ? { x: slot.x, y: slot.y } : { x: 150, y: CARE_TRAY_Y };
    activity();
    sleepUntil = 0;
    nextSleep = now + 120_000;
    tray = null;
    eating = { food, from, startedAt: now };
    // Consumed up front: dragging the pet away halfway through the animation is
    // not a reason to waste the treat.
    needs.hunger = careEat(food, needs.hunger);
    needs.mood = careClamp(needs.mood + food.mood);
    needs.energy = careClamp(needs.energy + food.energy);
    markNeedsDirty(now);
  }

  /**
   * End the meal: hearts, affection, and the line. `quiet` is for an interaction
   * that interrupted it — the points still land, the bubble belongs to whatever
   * the user just did.
   */
  function finishEating(quiet = false) {
    const done = eating;
    if (!done) return;
    eating = null;
    showHearts();
    const spent = performance.now();
    awardAffinity('feed', done.food.affinity);
    // A level-up bubble from that award outranks "yum"; leave it alone.
    if (!quiet && spent - affinitySpokeAt >= 600) say(liteT(done.food.lineKey), 3200);
    bumpAchievement('feeds');
    settleAchievements();
  }

  /** Start a play session: the wand swings, the pet lunges, catches pay off. */
  function startToy() {
    cancelShy();
    if (!config || pressed || dragging || reminderRunning || eating || tray || toy) return;
    const now = performance.now();
    activity();
    sleepUntil = 0;
    nextSleep = now + 120_000;
    toy = {
      startedAt: now,
      endsAt: now + CARE_TOY_SESSION_MS,
      nextPounceAt: now + CARE_TOY_FIRST_POUNCE_MS,
      catches: 0,
      pounce: null,
    };
    say(liteT('lite.care.toy.start'), 4200);
  }

  function endToy(quiet = false) {
    const session = toy;
    if (!session) return;
    // Cleared before the summary is built: a frame and a tap can both notice the
    // session is over in the same tick, and it must only end once.
    toy = null;
    if (quiet) return;
    say(session.catches > 0
      ? liteT('lite.care.toy.end', { n: session.catches })
      : liteT('lite.care.toy.endEarly'), 3600);
  }

  /** Per-frame half of the care loop (the hunger nudge runs on the 1 s timer). */
  function checkCare(now: number) {
    if (!config) return;
    driftHunger(now);
    if (tray && now - tray.openedAt >= CARE_TRAY_LIFETIME_MS) tray = null;
    if (eating && now - eating.startedAt >= CARE_EAT_DURATION_MS) finishEating();
    if (!toy) return;
    // Being carried, or held back by a reminder, is no time to chase a feather.
    if (dragging || reminderRunning) { endToy(true); return; }
    if (now >= toy.endsAt || toy.catches >= CARE_TOY_CATCH_LIMIT) { endToy(); return; }
    if (toy.pounce) {
      if (now < toy.pounce.until) return;
      toy.catches++;
      toy.pounce = null;
      toy.nextPounceAt = now + CARE_TOY_GAP_MIN_MS +
        Math.random() * (CARE_TOY_GAP_MAX_MS - CARE_TOY_GAP_MIN_MS);
      showHearts();
      awardAffinity('play');
      if (toy.catches === 1 && performance.now() - affinitySpokeAt >= 600) {
        say(liteT('lite.care.toy.catch'), 1600);
      }
      bumpAchievement('toyCatches');
      settleAchievements();
      return;
    }
    if (pressed || signVisible() || now < toy.nextPounceAt) return;
    const at = careToySwing(now - toy.startedAt);
    toy.pounce = { startedAt: now, until: now + CARE_TOY_POUNCE_MS, at };
    // Swat left, swat right: alternating keeps both paw poses in use.
    activeAction = {
      kind: toy.catches % 2 === 0 ? 'wave' : 'scratch',
      started: now,
      duration: CARE_TOY_POUNCE_MS,
    };
  }

  /** The pet mentions being hungry at most once every 25 minutes. */
  function checkHunger() {
    if (!config || !needsSeeded || !careIsHungry(needs.hunger)) return;
    if (pressed || eating || toy || tray || announceBlocked()) return;
    const now = Date.now();
    if (now - lastHungryAt < CARE_HUNGRY_GAP_MS) return;
    if (say(liteT(careHungerLevel(needs.hunger) === 'starving' ? 'lite.care.starving' : 'lite.care.hungry'),
      3600, false, SAY_AMBIENT)) lastHungryAt = now;
  }

  /**
   * What the care loop draws on top of the pet: the wand, the treat on its way
   * down, and the tray. Keeping all three here means the pet's own sprite is the
   * only thing the drawing branches have to worry about.
   */
  function drawCare(now: number) {
    if (toy) {
      const elapsed = now - toy.startedAt;
      const head = careToySwing(elapsed);
      // The feather dips towards the pet while it lunges, so the swat reads as
      // contact even though the wand never enters the pet's own box.
      const tip = { x: head.x, y: head.y + carePounceAmount(now, toy.pounce) * 26 };
      ctx.save();
      ctx.lineCap = 'round';
      ctx.strokeStyle = '#c98a5b';
      ctx.lineWidth = 4;
      ctx.beginPath();
      ctx.moveTo(CARE_TOY_GRIP.x, CARE_TOY_GRIP.y);
      ctx.quadraticCurveTo((CARE_TOY_GRIP.x + tip.x) / 2 + 8, (CARE_TOY_GRIP.y + tip.y) / 2, tip.x, tip.y);
      ctx.stroke();
      ctx.translate(tip.x, tip.y);
      ctx.rotate(Math.sin(elapsed / 260) * 0.35);
      ctx.fillStyle = '#ff8fb0';
      ctx.beginPath();
      ctx.ellipse(0, -7, 9, 18, 0.3, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = '#ffc2d4';
      ctx.beginPath();
      ctx.ellipse(-7, -2, 6, 13, -0.5, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = '#f2b24a';
      ctx.beginPath();
      ctx.arc(0, 9, 3.2, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }
    if (eating) {
      const elapsed = now - eating.startedAt;
      const at = careEatPosition(eating, elapsed);
      const bite = Math.max(0, Math.min(1, careEatBite(elapsed)));
      const size = Math.round(24 * (0.7 + 0.3 * Math.min(1, elapsed / CARE_EAT_DROP_MS)) * (0.55 + 0.45 * bite));
      ctx.save();
      ctx.globalAlpha = Math.min(1, bite * 1.8);
      ctx.font = `${Math.max(10, size)}px "Segoe UI Emoji", "Apple Color Emoji", "Microsoft YaHei", sans-serif`;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText(eating.food.icon, at.x, at.y);
      ctx.restore();
    }
    if (!tray) return;
    const willing = careWillEat(needs.hunger);
    for (const slot of careTraySlots()) {
      ctx.save();
      ctx.beginPath();
      ctx.arc(slot.x, slot.y, slot.r, 0, Math.PI * 2);
      ctx.fillStyle = '#fffaf2f5';
      ctx.fill();
      ctx.lineWidth = 2;
      ctx.strokeStyle = willing ? '#e9cbb6' : '#ddd3ca';
      ctx.stroke();
      // A pet that has just eaten still shows the tray, greyed out, so the
      // picture explains the refusal before the bubble says it.
      ctx.globalAlpha = willing ? 1 : 0.45;
      ctx.font = '24px "Segoe UI Emoji", "Apple Color Emoji", "Microsoft YaHei", sans-serif';
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText(slot.food.icon, slot.x, slot.y + 1);
      ctx.restore();
    }
  }

  // ---------- the health plan ----------
  /**
   * Three independent timers: the standing reminder the pet already had, plus a
   * look-away nudge and a drink-water nudge. Each is armed from `applyConfig`,
   * so changing the interval restarts that item's countdown and unchecking it
   * disarms it — the same contract the standing reminder has always had.
   */
  function checkHealthPlan() {
    if (!config) return;
    // A reminder is not worth interrupting a drag or another announcement for;
    // behind the gate the timer stays due and fires on a later tick instead
    // of being consumed unseen.
    if (pressed || announceBlockedFor(SAY_REMINDER)) return;
    const now = Date.now();
    if (config.eyeRestEnabled === true && nextEyeRestAt && now >= nextEyeRestAt) {
      nextEyeRestAt = now + litePetClampMinutes(config.eyeRestMinutes, 20) * 60_000;
      announceEyeRest();
    }
    if (config.waterEnabled === true && nextWaterAt && now >= nextWaterAt) {
      nextWaterAt = now + litePetClampMinutes(config.waterMinutes, 45) * 60_000;
      announceWater();
    }
  }

  function announceEyeRest() {
    activity();
    clickUntil = performance.now() + 700;
    playAction('stretch');
    // After the action: starting one clears whatever bubble was on screen.
    say(liteT('lite.pet.eyeRest'), 6000, false, SAY_REMINDER);
    bumpDaily('eye', true);
    bumpAchievement('healths');
    settleAchievements();
  }

  function announceWater() {
    activity();
    clickUntil = performance.now() + 900;
    say(liteT('lite.pet.water'), 6000, false, SAY_REMINDER);
    bumpDaily('water', true);
    bumpAchievement('healths');
    settleAchievements();
  }

  function checkReminders() {
    if (!config) return;
    const list = Array.isArray(config.reminders) ? config.reminders : [];
    if (!list.length) {
      handledReminders.clear();
      return;
    }
    // An id that has left the config finished its round trip; the pet is free to
    // notice the same id again if the user re-creates it.
    for (const id of Array.from(handledReminders)) {
      if (!list.some(item => item?.id === id)) handledReminders.delete(id);
    }
    const now = Date.now();
    const stale = list.filter(item => now - Number(item?.at) > REMINDER_GRACE_MS);
    const due = list.filter(item => {
      const at = Number(item?.at);
      return !!item?.text && at > 0 && at <= now && now - at <= REMINDER_GRACE_MS &&
        !handledReminders.has(item.id);
    });
    // Only the newest due reminder is announced; older ones in the same batch
    // would just queue up behind it.
    const next = due[due.length - 1];
    const free = !pressed && !announceBlocked() &&
      !(speechBusy() && speechPriority >= SAY_MESSAGE);
    const drop = new Set(stale.map(item => item.id));
    if (next && free) drop.add(next.id);
    if (drop.size) {
      void window.api.setConfig({ reminders: list.filter(item => !drop.has(item?.id)) })
        .catch(error => console.error('[lite-app] reminders:', error));
    }
    if (!next || !free) return;
    handledReminders.add(next.id);
    void runReminder(next.text);
  }

  // ---------- load awareness ----------
  // The pet mirrors the machine: a pinned CPU makes it sweat, a nearly empty
  // battery makes it nap, and plugging in wakes it right up. Everything here is
  // driven by `config.loadAwareness`, which is on by default and read-only in
  // the sense that nothing is ever sent back.
  const HOT_CPU = 85;
  const LOW_BATTERY = 20;
  const LOAD_POLL_MS = 4000;
  let lastLoadPoll = 0;

  function isLowBattery() {
    return !!load && load.available && load.batteryPercent !== null &&
      load.batteryPercent <= LOW_BATTERY && !load.charging;
  }

  function showMood(icon: string, until: number) {
    moodIcon = icon;
    moodUntil = Math.max(moodUntil, until);
    if (mood) mood.textContent = icon;
  }

  function reactToLoad(now: number) {
    if (!load || !load.available) return;
    // One hot reading is noise (a build step, a page load); two in a row is a
    // machine that is actually busy.
    hotPolls = load.cpu !== null && load.cpu >= HOT_CPU ? hotPolls + 1 : 0;
    if (hotPolls >= 2) {
      showMood('💦', now + LOAD_POLL_MS * 2);
      if (now - lastTiredAt > 5 * 60_000 && !announceBlocked() &&
          say(liteT('lite.pet.tired'), 3200, false, SAY_AMBIENT)) {
        lastTiredAt = now;
      }
    }
    if (isLowBattery()) {
      showMood('🪫', now + LOAD_POLL_MS * 3);
      if (!lowBatteryAnnounced && !announceBlocked() &&
          say(liteT('lite.pet.lowBattery'), 4000, false, SAY_AMBIENT)) {
        lowBatteryAnnounced = true;
      }
    }
    if (load.batteryPercent === null) return;
    if (wasCharging === false && load.charging) {
      lowBatteryAnnounced = false;
      showMood('⚡', now + LOAD_POLL_MS * 2);
      if (!announceBlocked()) say(liteT('lite.pet.pluggedIn'), 3200, false, SAY_AMBIENT);
    }
    wasCharging = load.charging;
  }

  async function pollLoad() {
    if (!config || config.loadAwareness === false) {
      load = null;
      hotPolls = 0;
      moodIcon = '';
      moodUntil = 0;
      return;
    }
    try {
      load = await window.api.getSystemLoad();
    } catch (error) {
      // An older backend without the command (or a platform that cannot answer)
      // simply means no reactions.
      load = null;
      console.error('[lite-app] system load:', error);
      return;
    }
    reactToLoad(performance.now());
  }

  window.setInterval(() => {
    if (!flight && !launchPending) {
      checkStandReminder();
      checkHealthPlan();
      checkHourlyChime();
      checkReminders();
      checkHunger();
      checkSleepNudge();
      checkHum();
      checkSmartLine();
      void pollKarinaMessages();
    }
    const now = performance.now();
    if (statsFlushAt && now >= statsFlushAt) {
      statsFlushAt = 0;
      flushStats();
    }
    if (now - lastLoadPoll >= LOAD_POLL_MS) {
      lastLoadPoll = now;
      void pollLoad();
    }
  }, 1000);

  async function loadCustom() {
    const serial = ++loadSerial;
    custom = null;
    customOutline = null;
    if (config?.skin !== 'custom') return;
    try {
      const record = await window.api.getCustomImage();
      if (!record.ok || !record.url) throw new Error(liteT('lite.image.missing'));
      const image = await liteLoadImage(record.url);
      // The automatic cutout already happened in Rust when the picture was
      // imported, so whatever is on disk is drawn as it is.
      const prepared = litePrepareImage(image);
      if (serial !== loadSerial) return;
      custom = prepared;
      customOutline = config?.customOutline ? litePetOutline(prepared.canvas) : null;
      (window as unknown as Record<string, unknown>).__petError = null;
    } catch (error) {
      if (serial !== loadSerial) return;
      // Always show the built-in cat if the custom image cannot be decoded.
      (window as unknown as Record<string, unknown>).__petError = `custom image: ${String(error)}`;
    }
  }

  /**
   * Load the installed pet pack the config names.
   *
   * The backend already validated the manifest and the sheet when it was
   * imported (src-tauri/src/petpack.rs), so this only has to find it and decode
   * the picture. A missing or unreadable pack leaves `pack` null, and `draw`
   * falls through to Bulu rather than leaving the window empty.
   */
  async function loadPack() {
    const serial = ++loadSerial;
    pack = null;
    packAnimation = '';
    if (config?.skin !== 'pack') return;
    const id = String(config.currentPetId ?? '');
    if (!id) return;
    try {
      const list = await window.api.petList();
      const entry = (list.pets ?? []).find(pet => pet?.id === id);
      if (!entry) throw new Error(liteT('lite.pack.notFound'));
      const source = entry.url ?? entry.spritesheet;
      if (!source) throw new Error(liteT('lite.pack.missingSheet', { file: id }));
      const sheet = await liteLoadImage(source);
      if (serial !== loadSerial) return;
      pack = { entry, sheet };
      (window as unknown as Record<string, unknown>).__petError = null;
    } catch (error) {
      if (serial !== loadSerial) return;
      (window as unknown as Record<string, unknown>).__petError = `pet pack: ${String(error)}`;
    }
  }

  function applyConfig(next: AppConfig) {
    const reload = !config || config.skin !== next.skin || config.customImagePath !== next.customImagePath ||
      config.customImageRevision !== next.customImageRevision ||
      config.customOutline !== next.customOutline ||
      // Switching between two packs changes nothing else, so the id is part of
      // what makes the appearance stale.
      config.currentPetId !== next.currentPetId;
    const reminderChanged = !config || config.standReminderEnabled !== next.standReminderEnabled ||
      config.standReminderMinutes !== next.standReminderMinutes;
    const chimeChanged = !config || config.hourlyChime !== next.hourlyChime;
    const healthChanged = !config || config.eyeRestEnabled !== next.eyeRestEnabled ||
      config.eyeRestMinutes !== next.eyeRestMinutes ||
      config.waterEnabled !== next.waterEnabled || config.waterMinutes !== next.waterMinutes;
    const loadChanged = !config || config.loadAwareness !== next.loadAwareness;
    // Strings come from the backend dictionary, so a language switch re-fetches it.
    const localeChanged = !config || config.locale !== next.locale;
    // The shelf is seeded once. After that this window owns it while it has
    // pending changes; a clean window still adopts a restored backup or an
    // external edit on the next broadcast.
    const firstAchievementConfig = !achievementsSeeded;
    if (firstAchievementConfig) achievementsSeeded = true;
    if (firstAchievementConfig || !achievementsDirty) achievements = achievementState(next);
    config = next;
    // The score and the lifetime click count only ever grow locally; a config
    // that already carries more (an older pet window, a hand-edited file) wins.
    affinityTotal = Math.max(affinityTotal < 0 ? 0 : affinityTotal, Number(next.affinity) || 0);
    clicksTotal = Math.max(clicksTotal < 0 ? 0 : clicksTotal, Number(next.statsClicks) || 0);
    if (firstAchievementConfig) settleAchievements(true);
    // The needs are taken from the config exactly once. From then on this window
    // owns them; a broadcast carrying the value it wrote a moment ago must not
    // roll the drift back.
    if (!needsSeeded) {
      const stats = next.petStats;
      needs = {
        mood: careStat(stats?.mood, CARE_NEEDS_DEFAULT.mood),
        energy: careStat(stats?.energy, CARE_NEEDS_DEFAULT.energy),
        hunger: careStat(stats?.hunger, CARE_NEEDS_DEFAULT.hunger),
      };
      needsSeeded = true;
      hungerAt = performance.now();
    }
    document.body.style.opacity = String(Math.max(0.5, Math.min(1, Number(next.opacity) || 1)));
    outfitName = typeof next.outfit === 'string' ? next.outfit : '';
    // Perching owns the window position (perch.rs follows the foreground
    // window), so a walk in progress has to end when it is switched on.
    if (!next.autoMove || next.perchOnWindow) stopWalking();
    if (localeChanged) void liteLoadDictionary().catch(error => console.error('[lite-app] i18n:', error));
    if (reminderChanged) {
      reminderRunId++;
      reminderRunning = false;
      const minutes = Math.max(1, Math.min(240, Number(next.standReminderMinutes) || 5));
      nextReminderAt = next.standReminderEnabled === false ? 0 : Date.now() + minutes * 60_000;
    }
    if (chimeChanged) nextHourAt = next.hourlyChime === false ? 0 : litePetNextLocalHour(Date.now());
    if (healthChanged) {
      // Opt-in habits: a config that predates them (no key at all) arms nothing,
      // and only an explicit `true` starts a countdown.
      nextEyeRestAt = next.eyeRestEnabled === true ? Date.now() + litePetClampMinutes(next.eyeRestMinutes, 20) * 60_000 : 0;
      nextWaterAt = next.waterEnabled === true ? Date.now() + litePetClampMinutes(next.waterMinutes, 45) * 60_000 : 0;
    }
    // Reading the machine is cheap but not free, so it happens on that switch and
    // on the poll timer — never per frame.
    if (loadChanged) void pollLoad();
    if (reload) { void loadCustom(); void loadPack(); }
    // A new skin, size or opacity is drawn on the next frame; the loop may well be
    // asleep by now (a settings change while the pet stands still), so ask for one.
    scheduleFrame();
  }

  /**
   * The dream bubble is a sleeping thing, so the only state this cares about is
   * `sleep` — a thrown pet is very much awake.
   */
  function updateDream(state: 'idle' | 'walk' | 'sleep' | 'click' | 'held' | 'thrown', now: number) {
    if (state !== 'sleep' && !perchSleepy) {
      dream.hidden = true;
      nextDreamAt = 0;
      dreamUntil = 0;
      return;
    }
    if (!nextDreamAt) nextDreamAt = now + 1200;
    if (now >= nextDreamAt && speech.hidden) {
      const dreams = ['🐟', '⭐', '💤', '🧶'];
      dream.textContent = perchSleepy && state !== 'sleep'
        ? '💤' : dreams[dreamIndex++ % dreams.length];
      dreamUntil = now + 1700;
      nextDreamAt = now + 5000;
    }
    dream.hidden = now >= dreamUntil || !speech.hidden;
    dream.style.left = `${Math.min(250, visibleRect.x + visibleRect.w * 0.68)}px`;
    dream.style.top = `${Math.max(6, visibleRect.y - 36)}px`;
  }

  /** Keep the load badge pinned above the pet's left shoulder while it is up. */
  function updateMood(now: number) {
    if (!mood) return;
    // Hunger shares this badge with the machine readings. A busy CPU or a dying
    // battery speaks first; an empty tummy shows whenever the load badge is quiet
    // — except while the pet is being fed, where the tray already says it and the
    // badge would sit half-hidden behind the speech bubble.
    const loadVisible = moodIcon !== '' && now < moodUntil;
    const hungry = careIsHungry(needs.hunger) && !tray && !eating;
    const icon = loadVisible ? moodIcon : hungry ? '🍽️' : '';
    mood.hidden = icon === '';
    if (!icon) return;
    mood.textContent = icon;
    mood.style.left = `${Math.max(6, visibleRect.x + visibleRect.w * 0.08)}px`;
    mood.style.top = `${Math.max(14, visibleRect.y - 28)}px`;
  }

  /** True while a reminder sign is on screen (the pet stays put for it). */
  function signVisible() {
    return !!sign && !sign.hidden;
  }

  function currentState(now: number): 'idle' | 'walk' | 'sleep' | 'click' {
    if (reminderRunning) return 'walk';
    // A meal and a pounce are both "busy" states: they hold the pet in place and
    // keep it from falling asleep halfway through.
    if (eating || (toy && toy.pounce)) return 'click';
    if (tray || toy) return 'idle';
    if (activeAction && now < activeAction.started + activeAction.duration) return 'click';
    if (clickUntil > now) return 'click';
    if (walkUntil > now) return 'walk';
    if (now < sleepUntil) return 'sleep';
    if (now >= nextSleep) {
      // A machine running out of battery drags the pet down with it: it naps
      // more often and for longer until the charger shows up.
      const low = isLowBattery();
      sleepUntil = now + (low ? 32_000 : 20_000);
      nextSleep = now + (low ? 55_000 : 120_000);
      return 'sleep';
    }
    return 'idle';
  }

  function update(now: number) {
    // A flying pet owns the window: no walk, no reminder trip, no chime may fight
    // the flight for the position while it is in the air. The flight lasts a couple
    // of seconds at most (friction ends it), so nothing else is starved by this.
    if (flight) { stepFlight(now); return; }
    if (!config || dragging || pressed || launchPending || reminderRunning) return;
    if (activeAction) {
      if (now < activeAction.started + activeAction.duration) return;
      activeAction = null;
    }
    if (walkUntil && now >= walkUntil) stopWalking();
    // The pet stands still for a meal, the tray and the whole play session; the
    // hunger clock and the wand keep running from `checkCare`.
    if (eating || tray || toy || now - landedAt < LAND_MS || clickUntil > now) return;
    // A pet holding up a reminder stays where the user can read it. A perching
    // pet stays on its window edge — the perch thread owns the position.
    if (!config.autoMove || config.perchOnWindow || walkUntil || now < nextWalk || signVisible() || currentState(now) === 'sleep') return;
    facing = Math.random() < 0.5 ? -1 : 1;
    walkUntil = now + 1600 + Math.random() * 1800;
    // The glide speed is derived from the gait, not tuned beside it: the stride
    // length over the stride duration, so the feet stay planted whether the pet
    // is resized or the animation speed changes. An imported pack declares its own
    // walking fps, so its legs are compared against the built-in 8 fps rather than
    // being assumed to match it.
    const packRate = pack ? litePackWalkFps(pack.entry.manifest) / gaitFps() : 1;
    gaitStartedAt = now;
    window.api.autoMoveStart(facing, gaitSpeed(gaitRate(config.animSpeed) * (packRate || 1), config.petScale));
  }

  // Use one stable envelope for all of Bulu's stances. The transparent
  // padding and bob must never push the native window around at an edge.
  function motionBox(): PetBox {
    if ((config?.skin === 'custom' && custom) || (config?.skin === 'pack' && pack)) return visibleRect;
    const size = 132 * gaitSize(config?.petScale);
    return { x: 150 - size / 2, y: 293 - size, w: size, h: size };
  }

  function drawBulu(now: number, state: string, action: typeof activeAction,
                    walkElapsed: number, rate: number, dx: number, dy: number) {
    const landing = Math.max(0, now - landedAt);
    const held = dragging || launchPending;
    const recovering = !held && !flight && !action && !pressed && state === 'idle' && landing < LAND_MS;
    const name = held ? 'held' : flight ? 'flight' : recovering ? 'landing' : action?.kind ?? state;
    if (name !== previousPose) {
      previousPose = name;
      poseStartedAt = now;
    }
    const elapsed = now - poseStartedAt;
    const blink = blinkColumn(now, name, !!action);
    let image = bulu, columns = 4, index = blink;
    let sx = 1, sy = 1;
    const size = 132 * gaitSize(config?.petScale);
    if (held || flight || recovering) {
      image = buluAirborne;
      columns = 8;
      index = 0;
      if (flight) {
        const launch = Math.min(1, flight.elapsed / REACH_MS);
        index = launch < 1 ? Math.round(8 * launch * (2 - launch)) : 8 + Math.floor(flight.phase) % 16;
        const turn = (now - flight.turnAt) / TURN_MS;
        if (turn < 1) index = 32 + Math.round(7 * (1 - Math.abs(turn * 2 - 1)));
        const contact = Math.min(1, (now - flight.impactAt) / 205);
        const squash = flight.impact * Math.sin(Math.PI * contact) * (1 - contact);
        sx = 1 - 0.13 * squash;
        sy = 1 + 0.095 * squash;
        // Keep the centre of mass steady as the front legs extend.
        dy -= size * 0.025 * Math.sin(Math.PI * launch);
      } else if (recovering) {
        index = landing < 180 ? Math.round(8 * Math.max(0, 1 - landing / 158))
          : 24 + Math.floor(8 * (landing - 180) / (LAND_MS - 180));
        const touch = Math.max(0, 1 - Math.abs(landing - 200) / 95);
        sx += 0.04 * touch;
        sy -= 0.095 * touch;
      } else if (elapsed < 105) {
        index = 31 - Math.floor(8 * elapsed / 105);
      }
    } else if (action) {
      image = actionImage(action.kind);
      columns = 16;
      const progress = Math.max(0, Math.min(1, (now - action.started) / action.duration));
      // A short toy pounce is one reach and return, never a full sped-up wave.
      index = toy?.pounce ? Math.round(12 * Math.sin(Math.PI * progress))
        : Math.min(ACTION_FRAMES - 1, Math.floor(progress * ACTION_FRAMES));
    } else if (state === 'walk') {
      if (buluWalk.complete && buluWalk.naturalWidth) {
        image = buluWalk;
        columns = 16;
        index = buluWalkFrame(walkElapsed, rate);
        dy += 3 * size / 192;
      } else index = 4 + gaitFrame(walkElapsed, rate);
    } else if (state === 'sleep') {
      // Close the eyes once. A small breathing cycle only needs a few
      // wakeups per second, even if the display refreshes at 144 Hz.
      index = 8 + Math.min(3, Math.floor(elapsed / 145));
      sy += 0.019 * Math.sin(elapsed / 540);
      poseWake = now + 80;
    } else if (state === 'click') {
      // React in place. Replaying the pounce row made even a tiny tap
      // teleport a sitting cat sideways, sometimes starting mid-jump.
      const t = Math.min(1, elapsed / 420);
      const dip = Math.sin(2 * Math.PI * t) * (1 - t);
      sx += 0.04 * dip;
      sy -= 0.075 * dip;
      index = t < 0.4 ? Math.round(3 * Math.sin(Math.PI * t / 0.4)) : 0;
    }
    if (!image.complete || !image.naturalWidth) {
      image = bulu;
      columns = 4;
      index = 0;
    }
    if (!image.complete || !image.naturalWidth) return;
    const cell = image.naturalWidth / columns;
    const w = size * sx, h = size * sy;
    const x = 150 - w / 2, y = 293 - h + dy;
    ctx.imageSmoothingEnabled = true;
    ctx.translate(dx, 0);
    // Seated drawings have their plume on the left, profiles on the right.
    const profile = image === buluAirborne || image === buluWalk || image === bulu && index >= 4;
    const mirror = profile ? facing > 0 : facing < 0;
    if (mirror) { ctx.translate(300, 0); ctx.scale(-1, 1); }
    leanForFlight(state, 150, y + h * 0.55, mirror);
    ctx.drawImage(image, index % columns * cell, Math.floor(index / columns) * cell, cell, cell, x, y, w, h);
    visibleRect = { x: x + dx, y, w, h };
    if (recovering) settleUntil = landedAt + LAND_MS;
  }

  function draw(now: number) {
    poseWake = Infinity;
    syncPixelRatio();
    ctx.clearRect(0, 0, 300, 300);
    // Airborne outranks everything the pet wanted to do: a thrown pet is being
    // flung, and the pose has to say so until it lands. Being carried is its own
    // state too: a pack may declare a `held` pose for it (Bulu already draws one
    // from the airborne sheet), and packs without one fall back to the walk cycle.
    const state: 'idle' | 'walk' | 'sleep' | 'click' | 'held' | 'thrown' =
      flight ? 'thrown' : dragging || launchPending ? 'held' : currentState(now);
    const action = activeAction && now < activeAction.started + activeAction.duration ? activeAction : null;
    const sizeScale = gaitSize(config?.petScale);
    // Bulu's shoulders rise inside the walk drawing. Only imported art
    // needs a separate body bob, driven by the same stride clock.
    if (state === 'walk') { if (!gaitStartedAt) gaitStartedAt = now; } else { gaitStartedAt = 0; }
    const walkElapsed = gaitStartedAt ? now - gaitStartedAt : 0;
    const gaitRateNow = gaitRate(config?.animSpeed);
    const bob = action ? 0
      : state === 'walk' ? gaitBob(walkElapsed, gaitRateNow)
      : state === 'click' ? -Math.abs(Math.sin(now / 90)) * 3
      : 0;
    // The care loop moves the whole pet instead of the sprite frames: up and
    // towards the wand during a lunge, down towards the treat while chewing. The
    // offset is folded into `x`/`y` so `visibleRect` keeps describing where the
    // pet actually ended up.
    const pounce = toy ? carePounceAmount(now, toy.pounce) : 0;
    const shiftX = toy?.pounce ? (toy.pounce.at.x - 150) * 0.12 * pounce : 0;
    const shiftY = -20 * pounce + (eating ? careChewDip(now - eating.startedAt) : 0);
    // An unknown skin (an install from before the line-up was trimmed) rides the
    // Bulu art rather than leaving the window blank.
    const target = config?.skin === 'custom' && custom ? 'custom'
      : config?.skin === 'pack' && pack ? 'pack'
      : 'bulu';

    ctx.save();
    // Bulu has a painted sleeping pose. Fading it would tint the fur with the desktop.
    ctx.globalAlpha = state === 'sleep' && target !== 'bulu' && !perchEdge ? 0.78 : 1;
    if (target === 'bulu') {
      drawBulu(now, state, action, walkElapsed, gaitRateNow, shiftX, shiftY);
    } else if (target === 'custom' && custom) {
      const bounds = custom.bounds;
      const fit = Math.min(145 / bounds.width, 148 / bounds.height) * sizeScale;
      const progress = action ? (now - action.started) / action.duration : 0;
      const pulse = action ? Math.sin(Math.PI * progress) : 0;
      const heightScale = action?.kind === 'stretch' ? 1 + pulse * 0.08 : action?.kind === 'yawn' ? 1 - pulse * 0.05 : 1;
      const lift = action?.kind === 'wave' || action?.kind === 'groom' ? Math.abs(Math.sin(progress * Math.PI * 4)) * 3 : 0;
      const width = bounds.width * fit, height = bounds.height * fit * heightScale;
      const x = 150 - width / 2 + shiftX, y = 293 - height + bob - lift + shiftY;
      ctx.imageSmoothingEnabled = true;
      // The picture pet is never mirrored, so its lean is a plain screen-space one.
      leanForFlight(state, x + width / 2, y + height / 2, false);
      if (customOutline) {
        // Stamp the silhouette around the picture for a sticker edge. The
        // thickness tracks the on-screen size, so it looks the same at any
        // petScale.
        const edge = Math.max(1, Math.round(width * 0.012));
        for (const [dx, dy] of OUTLINE_OFFSETS) {
          ctx.drawImage(customOutline, bounds.x, bounds.y, bounds.width, bounds.height,
            x + dx * edge, y + dy * edge, width, height);
        }
      }
      ctx.drawImage(custom.canvas, bounds.x, bounds.y, bounds.width, bounds.height, x, y, width, height);
      visibleRect = { x, y, w: width, h: height };
    } else if (target === 'pack' && pack && pack.sheet.complete && pack.sheet.naturalWidth) {
      // An imported character is drawn straight out of its own sheet: the state
      // picks the animation (`lite-pack.ts`), and an action the pack happens to
      // declare of that name wins over it. A pack without `wave` therefore still
      // walks and sleeps normally instead of freezing on a missing clip.
      const definition = pack.entry.manifest;
      // Draped over a window edge (perch.rs chose it): the perch pose wins
      // over idle/sleep/click. Crawling to a new edge walks.
      //
      // Anchor rule (B6): on a side/bottom edge, the taskbar seat, or a
      // ground sit, the pose is pinned by its edge anchor while every
      // standing pose (wave/yawn/stretch/scratch, file-hover reach, tray,
      // toy pounce, eating) is pinned by her feet — swapping between them
      // teleported her across the frame. So while anchored, those
      // reactions keep the perch/seat pose and read through squash,
      // rotation, hearts and the bubble only. A top perch and plain
      // ground keep the old behaviour: their anchors already agree.
      const anchoredPerch = perchEdge === 'left' || perchEdge === 'right' ||
        perchEdge === 'bottom' || taskbarSit || groundAct === 'sit';
      // A shy hide keeps the pose of the edge she is actually on (the old
      // code swapped every edge to perch-bottom and sank her to a fixed
      // clip, which left severed ears floating wherever she happened to
      // be). Ground/taskbar hides are handled in their own branches below.
      const shyNow = shyActive(now) && state !== 'held' && state !== 'thrown'
        && !dragging && !previewEdge && !descending && !perchMoving;
      // Screen side edges share the side pose; only the hide geometry
      // (slide/clip/mirror) differs, and that reads the full mode.
      const shyEdge = shyNow && shy && shy.mode !== 'ground' && shy.mode !== 'taskbar'
        ? shy.mode.replace('screen-', '') as LitePerchEdge : null;
      const perchName = shyEdge ? litePackPerchAnimation(definition, shyEdge)
        : previewEdge && dragging
        ? litePackPerchAnimation(definition, previewEdge)
        : perchEdge && !reminderRunning
        && state !== 'held' && state !== 'thrown' && !perchMoving && !descending && !groundAct
        && (anchoredPerch || (!action && !eating && !tray && !toy))
        ? litePackPerchAnimation(definition, perchEdge) : null;
      perchSleepy = !!perchName && lateNightSleepiness() > 0.3;
      // Carried / airborne outranks a care action the pack may also declare:
      // a wave that started a frame before the grab must not hide the held pose.
      // A file hovering over her gets the reaching (click) pose — unless she
      // is anchored, where the perch pose stays and the bubble does the work.
      // A weather moment dresses her for it (umbrella / scarf / startled)
      // under her little cloud, but the snap-preview and perch poses
      // outrank the outfit: draped on a frame she stays draped.
      const weatherPose = !action && !eating && !tray && !toy && !reminderRunning
        && !dragging && !previewEdge && !descending && !weatherBlockedByPerch()
        ? weatherPoseName(now) : null;
      const wanted = previewEdge && dragging && perchName ? perchName
        : descending ? (litePackAnimation(definition, 'landing') ? 'landing' : 'outfit-umbrella-idle')
        : state === 'held' || state === 'thrown' ? litePackStateName(state)
        : shyEdge && perchName ? perchName
        : shyNow && shy?.mode === 'taskbar' ? 'sleep'
        : shyNow && shy?.mode === 'ground' && groundAct !== 'sit' && groundAct !== 'sleep' ? 'click'
        : anchoredPerch && perchName ? perchName
        : taskbarSit || groundAct === 'sit' ? 'sleep'
        : groundAct === 'walk' ? 'walk'
        : groundAct === 'sleep' ? 'sleep'
        : groundAct === 'stretch' ? 'click'
        : perchMoving ? 'walk'
        : fileHover && !action && !eating ? 'click'
        : perchName ? perchName
        : weatherPose && litePackAnimation(definition, weatherPose) ? weatherPose
        : action ? action.kind : litePackStateName(state);
      // An outfit swaps in its own variant of the pose when the pack
      // declares one (`outfit-scarf-perch-top`, `outfit-scarf-idle`, …);
      // poses without a variant keep the normal art.
      const outfitWanted = outfitName ? `outfit-${outfitName}-${wanted}` : '';
      const name = litePackAnimationName(definition,
        outfitWanted && litePackAnimation(definition, outfitWanted) ? outfitWanted : wanted) ?? '';
      if (name !== packAnimation) { packAnimation = name; packAnimationStartedAt = now; }
      const animation = name ? litePackAnimation(definition, name) : null;
      // Contact shadow on a ground plane, and the landing-spot shadow while
      // dragging over blank space (drawn at the window's foot; the real
      // ground may be far below the 300px window).
      if (groundAct || descending || (dragging && shadowFraction >= 0)) {
        const near = groundAct ? 1 : descending ? 0.55 : 1 - shadowFraction;
        ctx.save();
        ctx.globalAlpha = 0.10 + 0.16 * near;
        ctx.fillStyle = '#1c2b3a';
        ctx.beginPath();
        ctx.ellipse(150, 294, 34 + 26 * near, 6 + 4 * near, 0, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }
      if (animation) {
        // A walk is measured from the start of the walk (the gait's clock), every
        // other animation from the moment it was selected.
        const elapsed = state === 'walk' || perchMoving ? walkElapsed || now - packAnimationStartedAt
          : now - packAnimationStartedAt;
        const frameIndex = litePackFrameIndex(animation, elapsed);
        if (animation.frames.length > 1 && (animation.loop !== false || frameIndex < animation.frames.length - 1)) {
          const ms = 1000 / (Number(animation.fps) > 0 ? Number(animation.fps) : 8);
          poseWake = now + ms - elapsed % ms;
        }
        const slot = animation.frames[frameIndex];
        const frame = litePackFrameRect(definition, slot);
        const fit = Math.min(148 / frame.w, 148 / frame.h) * sizeScale * (Number(definition.sprite.scale) || 1);
        const width = frame.w * fit, height = frame.h * fit;
        let x = 150 - width / 2 + shiftX, y = 293 - height + bob + shiftY;
        ctx.imageSmoothingEnabled = true;
        if (perchName && wanted === perchName) {
          // Pin the pose's anchor (where the edge crosses the art) to the
          // logical point perch.rs positioned on the window edge, then
          // breathe around it: a slow rise/fall, a tail-wag sway, a lean
          // towards the cursor, and a squash when patted. The side pose is
          // drawn peeking from the left; the right edge mirrors it.
          const perchMirrored = (previewEdge && dragging ? previewEdge : perchEdge) === 'right';
          const anchor = litePackPerchAnchor(definition, perchName, false);
          const anchorTargetY = 210;
          // Shy hide: slide behind the frame and clip on the edge line
          // itself (the anchor point perch.rs glued to the frame), so the
          // hidden side can never show a sliver of her. A window move
          // carries the whole pet window, clip included, in the same
          // frame. On a window side edge she also flips around the edge
          // line to behind the window (liteShyGeometry says which mirror
          // the peek needs); the flip is a scaleX through the line over
          // the first part of the slide, so she slips around the frame
          // instead of teleporting to its other side, and it only
          // reverses at the very end of the peek-out. Screen edges keep
          // the perch mirror and simply slide off-screen.
          const shyDepth = shyEdge && shy ? liteShyDepth(now - shy.startedAt) : 0;
          const shyGeo = shyEdge && shy
            ? liteShyGeometry(shy.mode, shyDepth, width, height)
            : null;
          const targetMirrored = shyGeo?.mirrored ?? perchMirrored;
          const flipT = shyGeo && targetMirrored !== perchMirrored
            ? Math.min(1, shyDepth / 0.35) : 1;
          const mirrorFactor = (perchMirrored ? -1 : 1)
            + ((targetMirrored ? -1 : 1) - (perchMirrored ? -1 : 1)) * flipT;
          const shiver = shyGeo && shy && now < shy.shiverUntil ? Math.sin(now / 28) * 1.6 : 0;
          // geo.dx is the final canvas slide; in draw coordinates the
          // mirror flips its sign.
          const shyDx = shyGeo ? (targetMirrored ? -shyGeo.dx : shyGeo.dx) : 0;
          x = 150 - anchor.x * width + shyDx + (shyEdge === 'top' || shyEdge === 'bottom' ? shiver : 0);
          y = anchorTargetY - anchor.y * height + (shyGeo?.dy ?? 0)
            + (shyEdge === 'left' || shyEdge === 'right' ? shiver : 0);
          if (shyGeo?.clip) {
            ctx.beginPath();
            ctx.rect(shyGeo.clip.x, shyGeo.clip.y, shyGeo.clip.w, shyGeo.clip.h);
            ctx.clip();
          }
          if (now - lastCursorPollAt > 300) {
            lastCursorPollAt = now;
            void window.api.cursorOffset?.().then(([dx, dy]) => {
              const far = Math.abs(dx) > 700 || Math.abs(dy) > 700;
              leanTargetX = far ? 0 : Math.max(-1, Math.min(1, dx / 500)) * 4;
              leanTargetY = far ? 0 : Math.max(-1, Math.min(1, dy / 500)) * 2;
            }).catch(() => {});
          }
          leanX += ((shyGeo ? 0 : leanTargetX) - leanX) * 0.08;
          leanY += ((shyGeo ? 0 : leanTargetY) - leanY) * 0.08;
          const sleepy = lateNightSleepiness();
          const breath = Math.sin(now / (900 + sleepy * 900));
          let scaleX = 1 - 0.008 * breath;
          let scaleY = 1 + 0.013 * breath;
          let rotation = 0.008 * Math.sin(now / 620) + leanX * 0.004;
          if (clickUntil > now) {
            // Patted while draped: a melting squash instead of a pose swap.
            const pat = Math.sin(Math.PI * Math.min(1, (clickUntil - now) / 580));
            scaleX += 0.035 * pat;
            scaleY -= 0.045 * pat;
            rotation += 0.02 * pat;
          }
          if (now < knockUntil) {
            rotation += 0.018 * Math.sin(now / 42);
          }
          if (action && !shyGeo) {
            // Anchored reaction (B6): the wave/yawn/stretch/scratch plays
            // as squash and sway around the edge anchor, never a pose swap.
            const progress = Math.max(0, Math.min(1, (now - action.started) / action.duration));
            const pulse = Math.sin(Math.PI * progress);
            if (action.kind === 'wave') rotation += 0.05 * Math.sin(progress * Math.PI * 4) * pulse;
            else if (action.kind === 'stretch') { scaleY += 0.05 * pulse; scaleX -= 0.02 * pulse; }
            else if (action.kind === 'yawn') { scaleY -= 0.04 * pulse; rotation += 0.02 * pulse; }
            else if (action.kind === 'scratch') rotation += 0.03 * Math.sin(now / 60) * pulse;
            else { scaleX += 0.02 * pulse; scaleY -= 0.025 * pulse; }
          }
          if (!shyGeo && (fileHover || tray || toy || eating)) {
            // Reaching for a file / treat / wand while draped: lean in.
            rotation += 0.025 * Math.sin(now / 300);
            scaleY += 0.015 * Math.sin(now / 300);
          }
          if (weather?.kind === 'wind') {
            rotation += 0.03 * Math.sin(now / 380);
          }
          ctx.translate(150 + leanX, anchorTargetY + leanY);
          ctx.rotate(rotation);
          ctx.scale(scaleX, scaleY);
          ctx.translate(-150, -anchorTargetY);
          if (mirrorFactor !== 1) {
            // Mirror (or mid-flip squeeze) around the edge line x=150;
            // factor -1 is the plain right-edge mirror.
            ctx.translate(150, 0); ctx.scale(mirrorFactor, 1); ctx.translate(-150, 0);
          }
          ctx.drawImage(pack.sheet, frame.x, frame.y, frame.w, frame.h, x, y, width, height);
          visibleRect = {
            x: mirrorFactor >= 0 ? 150 + mirrorFactor * (x - 150)
              : 150 + mirrorFactor * (x + width - 150),
            y, w: Math.abs(mirrorFactor) * width, h: height,
          };
          if (shyGeo?.clip) {
            // Only the exposed part is visible, clickable and bubbled over.
            const clip = shyGeo.clip;
            const ix = Math.max(visibleRect.x, clip.x);
            const iy = Math.max(visibleRect.y, clip.y);
            visibleRect = {
              x: ix, y: iy,
              w: Math.max(1, Math.min(visibleRect.x + visibleRect.w, clip.x + clip.w) - ix),
              h: Math.max(1, Math.min(visibleRect.y + visibleRect.h, clip.y + clip.h) - iy),
            };
          }
          poseWake = now + 50;
        } else if ((taskbarSit || groundAct === 'sit' || (shyNow && shy?.mode === 'taskbar')) && wanted === 'sleep') {
          // Sitting on the taskbar's top edge (anchor point again), legs
          // swinging: a gentle sway around the seat.
          y = groundAct === 'sit' ? 293 - height : 210 - height * 735 / 768;
          // Taskbar shy hide: sink behind the taskbar's top edge (the seat
          // anchor line), ears and eyes peeking over it. A ground sit has
          // no frame, so it only squashes in place.
          const seatShyGeo = shyNow && shy?.mode === 'taskbar' && groundAct !== 'sit'
            ? liteShyGeometry('taskbar', liteShyDepth(now - shy.startedAt), width, height)
            : null;
          const seatShyDepth = shyNow && shy ? liteShyDepth(now - shy.startedAt) : 0;
          if (seatShyGeo) {
            y += seatShyGeo.dy;
            if (now < (shy?.shiverUntil ?? 0)) x += Math.sin(now / 28) * 1.6;
            if (seatShyGeo.clip) {
              ctx.beginPath();
              ctx.rect(seatShyGeo.clip.x, seatShyGeo.clip.y, seatShyGeo.clip.w, seatShyGeo.clip.h);
              ctx.clip();
            }
          }
          ctx.translate(150, 210);
          let seatRotation = 0.022 * Math.sin(now / 640);
          let seatScaleX = 1;
          let seatScaleY = 1;
          if (action) {
            const progress = Math.max(0, Math.min(1, (now - action.started) / action.duration));
            const pulse = Math.sin(Math.PI * progress);
            seatRotation += action.kind === 'wave'
              ? 0.05 * Math.sin(progress * Math.PI * 4) * pulse
              : 0.03 * Math.sin(now / 60) * pulse;
            seatScaleX += 0.03 * pulse;
            seatScaleY -= 0.04 * pulse;
          }
          if (!seatShyGeo && (fileHover || tray || toy || eating)) seatRotation += 0.025 * Math.sin(now / 300);
          if (shyNow && shy?.mode === 'ground') {
            // Cover-face squash on a ground sit: no slide, no clip.
            seatScaleX += 0.04 * seatShyDepth;
            seatScaleY -= 0.06 * seatShyDepth;
            seatRotation += 0.03 * Math.sin(now / 240) * seatShyDepth;
          }
          if (clickUntil > now) {
            const pat = Math.sin(Math.PI * Math.min(1, (clickUntil - now) / 580));
            seatScaleX += 0.035 * pat;
            seatScaleY -= 0.045 * pat;
          }
          ctx.rotate(seatRotation);
          ctx.scale(seatScaleX, seatScaleY);
          ctx.translate(-150, -210);
          if (facing > 0) {
            ctx.translate(300, 0); ctx.scale(-1, 1);
          }
          ctx.drawImage(pack.sheet, frame.x, frame.y, frame.w, frame.h, x, y, width, height);
          visibleRect = { x, y, w: width, h: height };
          if (seatShyGeo?.clip) {
            const clip = seatShyGeo.clip;
            const iy = Math.max(visibleRect.y, clip.y);
            visibleRect = {
              x: visibleRect.x, y: iy, w: visibleRect.w,
              h: Math.max(1, Math.min(visibleRect.y + visibleRect.h, clip.y + clip.h) - iy),
            };
          }
          poseWake = now + 50;
        } else {
          if (shyNow && shy?.mode === 'ground') {
            // No frame on the ground: cover-face in place — squash and
            // sway around her feet, hearts do the rest. No slide, no
            // clip, and the click pose shares the idle foot anchor, so
            // nothing jumps.
            const depth = liteShyDepth(now - shy.startedAt);
            const shiverX = now < shy.shiverUntil ? Math.sin(now / 28) * 1.6 : 0;
            ctx.translate(150 + shiverX, 293);
            ctx.rotate(0.035 * Math.sin(now / 240) * depth);
            ctx.scale(1 + 0.045 * depth, 1 - 0.065 * depth);
            ctx.translate(-150, -293);
          }
          if (now < landSquashUntil) {
            // Touchdown: feet planted, body squashes, then recovers.
            const squash = Math.sin(Math.PI * Math.min(1, (landSquashUntil - now) / 420));
            ctx.translate(150, 293);
            ctx.scale(1 + 0.07 * squash, 1 - 0.09 * squash);
            ctx.translate(-150, -293);
          }
          // Startled by thunder she trembles; in wind she sways on her feet.
          if (weatherPoseName(now) === 'scared' && wanted === 'scared') {
            ctx.translate(Math.sin(now / 26) * 1.7, Math.abs(Math.sin(now / 34)) * 1.2);
          } else if (weather?.kind === 'wind') {
            ctx.translate(150, 293);
            ctx.rotate(0.028 * Math.sin(now / 420));
            ctx.translate(-150, -293);
          }
          if (facing > 0) {
            ctx.translate(300, 0); ctx.scale(-1, 1);
          }
          leanForFlight(state, x + width / 2, y + height / 2, facing > 0);
          ctx.drawImage(pack.sheet, frame.x, frame.y, frame.w, frame.h, x, y, width, height);
          visibleRect = { x, y, w: width, h: height };
        }
      }
    }
    ctx.restore();
    drawCare(now);
    drawWeather(now);
    updateDream(state, now);
    updateMood(now);
    // The sign follows the pet instead of being pinned to wherever it arrived.
    if (signVisible()) sign!.style.bottom = `${Math.min(248, 300 - visibleRect.y + 44)}px`;
    if (!speech.hidden) {
      speech.style.bottom = `${Math.min(240, 300 - visibleRect.y + 6)}px`;
      // While shy-hiding the bubble sits over the exposed part, not the
      // middle of the window where the rest of her used to be.
      speech.style.left = shyActive(now)
        ? `${Math.max(70, Math.min(230, visibleRect.x + visibleRect.w / 2))}px`
        : '50%';
    }
  }

  async function pollEdge(now: number) {
    if (!walkUntil || now - lastEdgePoll < 260) return;
    lastEdgePoll = now;
    const gaps = await window.api.windowEdgeGaps(motionBox()).catch(() => null);
    if (gaps && (facing < 0 ? gaps.left : gaps.right) < 16) stopWalking();
  }

  /**
   * How long an idle pet may go without a frame. The pet's own one-second check
   * tick (reminders, hunger, the hourly chime, the machine reading) keeps running
   * on its own timer, so this is only a backstop for anything those checks turn on.
   */
  const IDLE_WAKE_MS = 1000;
  /** A wake-up that is already armed, or null while the loop is running. */
  let wakeTimer: number | null = null;
  /** True between asking for a frame and running it, so two callers cannot double up. */
  let framePending = false;

  /**
   * Is anything on screen moving by itself right now?
   *
   * Every reason to keep drawing at full rate has to be in here, or the pet freezes
   * until something else wakes it: flight and recovery, dragging and long
   * presses, a reminder trip that walks the pet
   * to the middle of the screen, and the states that read the clock (`walk` / `click`
   * body bob, the tray, a meal, the feather wand) all animate from `now`.
   */
  function animating(now: number): boolean {
    if (flight || launchPending || dragging || pressed || reminderRunning || now < settleUntil) return true;
    if (walkUntil > now || clickUntil > now) return true;
    if (activeAction && now < activeAction.started + activeAction.duration) return true;
    if (tray || eating || toy) return true;
    if (perchEdge || perchMoving || fileHover || taskbarSit || groundAct || descending || previewEdge || now < landSquashUntil || now < knockUntil || shyActive(now)) return true;
    if (weather) return true;
    return false;
  }

  /** When a sleeping loop has to look again, in milliseconds from now. */
  function nextWakeDelay(now: number): number {
    let wake = Math.min(now + IDLE_WAKE_MS, poseWake);
    // Both eyelids use intermediate poses. Wake only for the next one.
    if (blinkUntil > now) {
      const start = blinkUntil - BLINK_MS;
      for (const edge of [20, 42, 102, 142, BLINK_MS]) {
        if (start + edge > now) { wake = Math.min(wake, start + edge); break; }
      }
    } else if (nextBlinkAt > now) wake = Math.min(wake, nextBlinkAt);
    if (activeAction) wake = Math.min(wake, activeAction.started + activeAction.duration);
    if (walkUntil > now) wake = Math.min(wake, walkUntil);
    if (sleepUntil > now) wake = Math.min(wake, sleepUntil);
    if (dreamUntil > now) wake = Math.min(wake, dreamUntil);
    return Math.max(0, wake - now);
  }

  /**
   * Ask for a frame from outside the loop.
   *
   * The loop sleeps while nothing moves, so a state change made by an event (the
   * button going down, a stroke, a menu action, a new skin) has to wake it or the
   * pet would look frozen until its one-second backstop happened to fire. Calling
   * this twice is harmless: the second call finds a frame already on its way.
   */
  function scheduleFrame() {
    if (framePending) return;
    if (wakeTimer !== null) {
      window.clearTimeout(wakeTimer);
      wakeTimer = null;
    }
    framePending = true;
    requestAnimationFrame(frame);
  }

  /**
   * The pet's frame loop.
   *
   * It used to re-arm itself unconditionally, so the canvas was repainted 60 times
   * a second for as long as the app ran — including the hours it spends standing
   * still, where nothing changes between two blinks. An app that sells itself on
   * being a lightweight desktop pet cannot idle at 60 fps, so a frame is only asked
   * for while something is actually moving and the loop sleeps (at most a second at
   * a time) otherwise.
   *
   * Being the loop's only entry point, `frame` stays callable directly: the test
   * harnesses drive it by hand with their own clock.
   */
  function frame(now: number) {
    framePending = false;
    wakeTimer = null;
    try {
      // Self-heal an interrupted crawl: perch.rs crawls for at most
      // ~1.6 s and always announces arrival, so a "moving" older than
      // 3 s lost its arrival event — settle into the perch/idle pose
      // instead of walking in place at the edge forever.
      if (perchMoving && now - perchMovingSince > 3000) perchMoving = 0;
      // Flag watchdog (B5): every pose flag Rust arms has a matching
      // disarm event, and a lost one must not pin her in that pose
      // forever. Timeouts are generous against the real durations
      // (descent ~150 px/s, taskbar sit 60-120 s, hover events repeat
      // while a file is held over her, preview only lives in a drag).
      if (previewEdge && (!dragging || now - previewSince > 15_000)) previewEdge = null;
      if (descending && now - descendingSince > 20_000) descending = false;
      if (fileHover && now - fileHoverSince > 6000) { fileHover = false; fileHoverSaid = false; }
      if (taskbarSit && now - taskbarSitSince > 180_000) taskbarSit = false;
      // Shy-hide watchdog: the animation ends itself at LITE_SHY_TOTAL_MS;
      // anything older (a lost frame, a stuck clock) restores her fully
      // rather than leaving her half behind the frame forever. Sleep
      // onset also outranks hiding.
      if (shy && (now - shy.startedAt > LITE_SHY_TOTAL_MS + 1500 || sleepUntil > now)) cancelShy();
      else if (shy && now - shy.startedAt >= LITE_SHY_TOTAL_MS) cancelShy();
      checkLongPress(now);
      checkCare(now);
      update(now);
      void pollEdge(now);
      draw(now);
    } catch (error) {
      (window as unknown as Record<string, unknown>).__petError = `draw: ${String(error)}`;
    }
    if (animating(now)) {
      framePending = true;
      requestAnimationFrame(frame);
      return;
    }
    wakeTimer = window.setTimeout(scheduleFrame, nextWakeDelay(now));
  }

  // ---------- taps, double taps and holds ----------
  /** Long enough to read as a deliberate hold, short enough not to feel stuck. */
  const LONG_PRESS_MS = 700;
  const DOUBLE_TAP_MS = 320;

  function isAsleep(now: number) {
    return sleepUntil > now;
  }

  /** One tap: a word from the spot that was touched, or a sleepy complaint. */
  function tapReaction(region: PetRegion, now: number) {
    // Touching the pet ends a play session, with a summary of how it went.
    if (toy) { endToy(); return; }
    // A level-up (or the first hello of the day) says something worth more than
    // the poke line, and it came from this very tap.
    if (now - affinitySpokeAt < 600) return;
    if (isAsleep(now)) {
      // Woken up on purpose: the pet sits up first, then grumbles.
      sleepUntil = 0;
      nextSleep = now + 120_000;
      dream.hidden = true;
      say(liteT('lite.pet.sleepPoke'), 2400);
      return;
    }
    say(drawSmartLine('pet') ?? liteT(region === 'head' ? 'lite.pet.pokeHead' : 'lite.pet.pokeBody'), 2200);
  }

  /**
   * A hold that never turned into a drag. Checked from the frame loop rather than
   * a timer: while the pointer rests on the pet no pointer event arrives to
   * notice it, and the loop is already running anyway.
   */
  function checkLongPress(now: number) {
    if (!pressed || dragging || longPressFired || reminderRunning || !config || shyActive(now)) return;
    if (now - pressStartedAt < LONG_PRESS_MS) return;
    longPressFired = true;
    // Held too long: the pet stops enjoying it, scratches its head and asks.
    activity();
    startAction('scratch', now);
    say(drawSmartLine('longpress') ?? liteT('lite.pet.longPress'), 2600);
    bumpAchievement('holds');
    settleAchievements();
  }

  function hit(x: number, y: number) {
    const px = Math.floor(x), py = Math.floor(y);
    if (px < 0 || py < 0 || px >= 300 || py >= 300) return false;
    // Care props live on the same canvas, so they are part of the hit test by
    // default. The tray is meant to be clicked; the wand is only there to look
    // at, and letting it capture the cursor would swallow clicks aimed at the
    // desktop wherever the feather happens to be.
    if (tray && careFoodAt(x, y)) return true;
    if (toy && careToyHits(x, y, careToySwing(performance.now() - toy.startedAt))) return false;
    // `getImageData` reads backing-store pixels and ignores the context transform,
    // while every caller here passes CSS (0-300) coordinates — so the lookup has
    // to move with the pixel ratio. Reading CSS pixels straight was what made the
    // pet stay click-through on any scaled display: no dragging, no right-click
    // menu, because both are gated on this test.
    try { return ctx.getImageData(Math.round(px * dpr), Math.round(py * dpr), 1, 1).data[3] > 24; }
    catch { return px >= visibleRect.x && px <= visibleRect.x + visibleRect.w && py >= visibleRect.y && py <= visibleRect.y + visibleRect.h; }
  }
  (window as unknown as { __boolooHitTest: (x: number, y: number) => boolean }).__boolooHitTest = hit;
  (window as unknown as { __boolooVisualBounds: () => PetBox }).__boolooVisualBounds = motionBox;

  window.api.onFileDrop(({ paths, position }) => {
    fileHover = false;
    fileHoverSaid = false;
    // Two separate switches: fileDropReactions is bubble/reaction only,
    // fileDropInboxEnabled is the transfer only. Either alone still works.
    const reactions = config?.fileDropReactions !== false;
    const inbox = config?.fileDropInboxEnabled !== false;
    if ((!reactions && !inbox) || !Array.isArray(paths) || paths.length === 0 ||
        !position || !Number.isFinite(position.x) || !Number.isFinite(position.y)) return;
    const scale = window.devicePixelRatio || 1;
    if (!hit(position.x / scale, position.y / scale)) return;
    activity();
    clickUntil = performance.now() + 1100;
    // Ask before marking: the hello bonus means "today has not been seen yet",
    // and marking the day first would answer that question itself.
    greetIfFirstToday(!reactions);
    markActiveDay();
    awardAffinity('fileDrop', undefined, !reactions);
    if (reactions) say(liteFileReaction(paths));
    bumpAchievement('fileDrops');
    settleAchievements(false, !reactions);
    if (!inbox) return;
    // The drop is also a hand-off: Rust copies the files into Karina's inbox
    // folder on the desktop, in a background thread so a big drop never
    // freezes her. The confirmation bubble waits for the karina-inbox-done
    // event (or the call itself when it completes inline), and the reaction
    // line gets a moment first so both can be read. With reactions off the
    // transfer is silent.
    inboxPending.push({ paths, reactions });
    void (async () => {
      try {
        const result = await window.api.karinaInboxDrop?.(paths);
        if (result && !result.pending) confirmInbox(result);
      } catch (error) {
        inboxPending.shift();
        console.error('[lite-app] karina inbox:', error);
      }
    })();
  });
  const confirmInbox = (result: { copied: number; names?: string[] }) => {
    const drop = inboxPending.shift();
    if (!drop?.reactions) return;
    window.setTimeout(() => {
      const confirm = () => {
        if (result.copied > 0) {
          const flavour = karinaFileLine(result.names ?? drop.paths);
          say(flavour
            ? `${flavour}（${result.copied} 个文件已转交 Karina 📩）`
            : `收到啦，${result.copied} 个文件已经转交给 Karina 📩`, 4200);
        } else {
          say('这个我收不了……文件夹或者太大的文件不行哦。', 4200);
        }
      };
      if (announceBlocked()) deferAnnounce(confirm);
      else confirm();
    }, 1400);
  };
  window.api.onKarinaInboxDone?.(confirmInbox);
  window.api.onPetAction((name) => {
    if (name === 'sleep-now') {
      cancelShy();
      cancelWeather();
      activity();
      sleepUntil = performance.now() + 10 * 60_000;
      say('好，我睡一会儿……', 3000);
      scheduleFrame();
      return;
    }
    playAction(name);
  });
  // Hidden (menu / fullscreen foreground) reaches the gate two ways: the
  // document visibility, and explicit perch-edge payloads if Rust sends
  // them. Either way announcements defer instead of firing unseen.
  document.addEventListener?.('visibilitychange', () => {
    petHidden = (document as unknown as { hidden?: boolean }).hidden === true;
    if (petHidden) cancelShy();
    if (!petHidden) schedulePendingWeather(1000);
  });
  window.api.onPerchEdge?.((announced) => {
    // Screen side edges arrive as `screen:left` / `screen:right`: same
    // perch pose as the window edge, but a shy hide there slides
    // off-screen instead of behind a window, so the context keeps the
    // distinction while everything else reads the plain edge name.
    const screenSide = announced === 'screen:left' || announced === 'screen:right';
    const edge = screenSide ? announced.slice('screen:'.length) : announced;
    // Crawl, descent, ground, edge change, hide/fullscreen: any perch
    // state change cancels a shy hide, whose clip belongs to the old
    // frame. (A snap preview only arms during a drag, which already
    // cancelled it at drag start.)
    if (!edge.startsWith('preview:')) cancelShy();
    if (screenSide) shyContext = edge === 'left' ? 'screen-left' : 'screen-right';
    else if (edge === 'top' || edge === 'bottom' || edge === 'left' || edge === 'right') shyContext = edge;
    else if (edge === 'taskbar') shyContext = 'taskbar';
    else if (!edge.startsWith('preview:') && edge !== 'visible') shyContext = 'ground';
    if (edge === 'hidden' || edge === 'fullscreen') {
      petHidden = true;
    } else if (edge === 'visible') {
      petHidden = false;
      schedulePendingWeather(1000);
    } else if (edge.startsWith('moving:')) {
      perchMoving = edge.endsWith('left') ? -1 : 1;
      perchMovingSince = performance.now();
      facing = perchMoving;
      taskbarSit = false;
    } else if (edge.startsWith('preview:')) {
      const name = edge.slice('preview:'.length);
      previewEdge = name === 'top' || name === 'bottom' || name === 'left' || name === 'right'
        ? name : null;
      if (previewEdge) previewSince = performance.now();
    } else if (edge === 'descend' || edge === 'hop') {
      cancelWeather();
      descending = true;
      descendingSince = performance.now();
      groundAct = null;
      perchEdge = null;
      previewEdge = null;
      taskbarSit = false;
      shadowFraction = -1;
    } else if (edge === 'landed') {
      descending = false;
      groundAct = 'idle';
      landSquashUntil = performance.now() + 420;
      schedulePendingWeather(1500);
      if (Math.random() < 0.3) {
        const lines = ['落地成功！', '飘下来啦，站稳了。', '伞收好，我到啦。'];
        window.setTimeout(() => {
          if (!announceBlocked()) {
            say(lines[Math.floor(Math.random() * lines.length)], 2600, false, SAY_AMBIENT);
          }
        }, 350);
      }
    } else if (edge.startsWith('ground:')) {
      const [, act, dir] = edge.split(':');
      // Sitting down or lying down to sleep ends the weather moment;
      // standing and strolling on the ground may keep it.
      if (act === 'sit' || act === 'sleep') cancelWeather();
      groundAct = act || 'idle';
      descending = false;
      perchEdge = null;
      taskbarSit = false;
      perchMoving = 0;
      if (dir === 'left' || dir === 'right') facing = dir === 'left' ? -1 : 1;
      if (act === 'stretch') playAction('stretch');
      if (act === 'idle' || act === 'walk' || act === 'stretch') schedulePendingWeather(1500);
    } else {
      // Arriving on a side/bottom edge (or the taskbar seat) ends any
      // weather moment at once: draped there, the outfit pose and cloud
      // do not fit and used to leave her stuck standing in the frame.
      // A top edge may keep the weather — pose and cloud fit there.
      if (edge === 'left' || edge === 'right' || edge === 'bottom' || edge === 'taskbar') {
        cancelWeather();
      }
      perchMoving = 0;
      descending = false;
      groundAct = null;
      previewEdge = null;
      taskbarSit = edge === 'taskbar';
      if (taskbarSit) taskbarSitSince = performance.now();
      perchEdge = edge === 'top' || edge === 'bottom' || edge === 'left' || edge === 'right'
        ? edge : null;
      // Back somewhere weather fits: a pending moment may play now.
      if (edge === 'top' || edge === 'none') schedulePendingWeather(1500);
    }
    scheduleFrame();
  });
  window.api.onKarinaShadow?.((fraction) => {
    shadowFraction = fraction;
    scheduleFrame();
  });
  window.api.onFileDragHover?.((hovering, position) => {
    // The hover pose/bubble is the reaction switch; with it off a held
    // file is not reacted to at all (the transfer switch is separate).
    if (config?.fileDropReactions === false) {
      fileHover = false;
      fileHoverSaid = false;
      return;
    }
    let over = hovering;
    if (hovering && position && Number.isFinite(position.x)) {
      const scale = window.devicePixelRatio || 1;
      over = hit(position.x / scale, position.y / scale);
    }
    if (over) fileHoverSince = performance.now();
    if (over && !fileHover && !fileHoverSaid) {
      fileHoverSaid = true;
      say(config?.fileDropInboxEnabled === false
        ? '放这儿，我陪你看看 📩'
        : '放这儿，我转交给 Karina 📩', 3000);
    }
    if (!hovering) fileHoverSaid = false;
    fileHover = over;
    scheduleFrame();
  });
  window.api.onTypingCheer?.(() => {
    userLongIdle = false;
    if (!config || config.typingCheerEnabled === false || pressed || tray || toy || eating) return;
    if (liteCurrentLocale() !== 'zh') return;
    const cheer = () => {
      showHearts();
      say(KARINA_CHEER_LINES[Math.floor(Math.random() * KARINA_CHEER_LINES.length)], 3800);
    };
    if (announceBlockedFor(SAY_INTERACTION)) deferAnnounce(cheer, 30_000);
    else cheer();
  });
  window.api.onIdleCheck?.(() => {
    userLongIdle = true;
    if (!config || pressed) return;
    // A long idle spell earns a weather moment once the knock has had its
    // say; the idle timer re-arms only after Yunny is active again, so
    // this cannot repeat back to back. The moment stays pending until it
    // plays — a drag or a perch in between does not lose it.
    idleWeatherPending = true;
    window.setTimeout(() => void startWeather('idle'), 7000);
    if (config.idleKnockEnabled === false) return;
    const knock = () => {
      knockUntil = performance.now() + 1400;
      say('Yunny，还在吗？敲敲边框找你……', 5200);
      scheduleFrame();
    };
    if (announceBlockedFor(SAY_INTERACTION)) deferAnnounce(knock, 5 * 60_000);
    else knock();
  });
  window.api.onWakeGreeting?.(() => {
    userLongIdle = false;
    if (!config || pressed) return;
    const greet = () => {
      activity();
      playAction('stretch');
      const hour = new Date().getHours();
      say(hour >= 5 && hour < 11 ? '早安，Yunny！伸个懒腰，今天也加油。'
        : hour >= 11 && hour < 18 ? '回来啦！我刚睡醒，伸个懒腰。'
        : '晚上好，Yunny。等你好久啦。', 5200);
    };
    if (announceBlockedFor(SAY_INTERACTION)) deferAnnounce(greet, 5 * 60_000);
    else greet();
  });
  window.api.onClipboardLong?.(() => {
    if (!config || config.clipboardPromptEnabled === false || pressed) return;
    const prompt = () => {
      if (say('复制了好长一段……要我帮你总结吗？点我打开聊天。', 7000)) {
        speech.classList?.add('clickable');
      }
    };
    if (announceBlockedFor(SAY_INTERACTION)) deferAnnounce(prompt, 5 * 60_000);
    else prompt();
  });
  speech.addEventListener?.('click', () => {
    if (!speech.classList.contains('clickable')) return;
    speech.classList?.remove('clickable');
    speech.hidden = true;
    speechPriority = -1;
    speechUntil = 0;
    window.api.openMuseChat?.();
  });
  // The right-click menu and the settings panel both reach the pet through this
  // one event; the payload is "tray", "toy" or "feed:<id>".
  window.api.onPetCare((action) => {
    if (action === 'tray') { openTray(); return; }
    if (action === 'toy') { startToy(); return; }
    if (action.startsWith('feed:')) {
      const food = careFoodById(action.slice(5));
      if (food) startEating(food);
    }
  });

  canvas.addEventListener('mousemove', (event) => {
    // A pointer on the move can be a stroke, a drag or a hover reaction, and every
    // one of those is drawn: the loop sleeps while nothing happens, so it is woken
    // here rather than by its one-second backstop.
    scheduleFrame();
    petStrokeMove(event.offsetX, event.offsetY, event.buttons);
    const over = dragging || pressed || hit(event.offsetX, event.offsetY);
    if (over !== lastHover) {
      lastHover = over;
      window.api.setClickThrough(!over);
      canvas.style.cursor = over ? 'grab' : 'default';
    }
    if (!pressed) return;
    // The last position still counts as part of the gesture: the release that ends
    // the throw is usually the button coming up during a move, not a separate event.
    sampleDrag(event.screenX, event.screenY);
    if (event.buttons === 0) { release(); return; }
    if (!dragging && Math.hypot(event.screenX - pressAt.x, event.screenY - pressAt.y) > 5) {
      dragging = true; perchEdge = null; cancelShy(); shyContext = 'ground';
      previewEdge = null; descending = false; taskbarSit = false;
      fileHover = false; fileHoverSaid = false;
      cancelWeather(); activity(); canvas.style.cursor = 'grabbing';
      const initialDx = event.screenX - pressAt.x;
      if (Math.abs(initialDx) >= 2) facing = initialDx < 0 ? -1 : 1;
      lastDragScreenX = event.screenX;
    }
    if (dragging) {
      const dx = event.screenX - lastDragScreenX;
      if (Math.abs(dx) >= 2) facing = dx < 0 ? -1 : 1;
      lastDragScreenX = event.screenX;
      window.api.dragMove();
    }
  });
  canvas.addEventListener('mousedown', (event) => {
    if (event.button !== 0 || !hit(event.offsetX, event.offsetY)) return;
    // A held button is one of the states the loop stays awake for (the long press is
    // noticed from a frame), so waking it here is what starts that clock.
    scheduleFrame();
    // Grabbing a pet in mid-air catches it: the flight ends where it was caught,
    // and the drag that follows starts from there like any other.
    gestureId++;
    launchPending = false;
    flight = null;
    groundAct = null;
    descending = false;
    previewEdge = null;
    taskbarSit = false;
    fileHover = false;
    fileHoverSaid = false;
    landedAt = -Infinity;
    clickUntil = 0;
    dragSamples.length = 0;
    sampleDrag(event.screenX, event.screenY);
    // A tap on a treat feeds it; a tap anywhere else on the pet while the tray is
    // up puts the tray away and falls through to the normal tap reaction.
    if (tray) {
      const food = careFoodAt(event.offsetX, event.offsetY);
      if (food) {
        event.preventDefault();
        tray = null;
        startEating(food);
        return;
      }
      tray = null;
    }
    reminderRunId++;
    reminderRunning = false;
    resetPetting();
    pressed = true; pressAt = { x: event.screenX, y: event.screenY };
    pressRegion = regionAt(event.offsetX, event.offsetY) ?? 'body';
    pressStartedAt = performance.now();
    longPressFired = false;
    activity(); window.api.dragBegin(motionBox());
  });
  function release() {
    if (!pressed) return;
    const wasDragging = dragging;
    // One judgement call, two gates (src/renderer/lite-throw.ts): the hand had to be
    // fast somewhere in the window *and* still moving when the button came up. It is
    // made here, before the drag is handed back, because the answer also decides
    // whether the drop may dock the pet to a screen edge — a flick starts its flight
    // from exactly where the cursor is, so the magnet stays out of that gesture.
    window.api.dragEnd(motionBox(), false);
    pressed = false; dragging = false; canvas.style.cursor = 'grab';
    previewEdge = null;
    fileHover = false;
    fileHoverSaid = false;
    // No throwing any more: Rust decides snap-perch (edge dwell) vs umbrella
    // float-down to the ground below vs staying put.
    if (wasDragging) {
      shadowFraction = -1;
      window.api.karinaDrop?.();
      scheduleFrame();
      return;
    }
    if (longPressFired) return;
    // A tap answers from where the pet was touched; two taps in quick succession
    // are read as affection rather than as two pokes.
    const now = performance.now();
    // Every tap counts towards the day's heatmap square, whether the pet was
    // asleep, happy about it or not.
    userLongIdle = false;
    bumpDaily('clicks');
    clicksTotal = (clicksTotal < 0 ? 0 : clicksTotal) + 1;
    // Every fiftieth pat gets counted out loud, after the tap's own answer.
    if (clicksTotal % 50 === 0) {
      const total = clicksTotal;
      window.setTimeout(() => {
        const line = () => say(`这是你摸我的第 ${total} 次啦，记账本上都写着呢。`, 4200);
        if (announceBlocked()) deferAnnounce(line);
        else line();
      }, 2000);
    }
    greetIfFirstToday();
    markActiveDay();
    awardAffinity('tap');
    noteTapMoment();
    clickUntil = now + 580;
    activity();
    // Tapping the exposed ears/part while she hides: a shiver and hearts,
    // but she stays hidden — it neither ends the hide early nor extends
    // it, and only the first few taps answer so it cannot be farmed.
    if (shyActive(now) && shy) {
      if (shy.earTaps < 3) {
        shy.earTaps++;
        shy.shiverUntil = now + 450;
        showHearts();
      }
      scheduleFrame();
      return;
    }
    // Patted a lot in a short burst: she gets shy and hides behind the
    // frame (or covers her face on the ground) for a few seconds.
    tapTimes.push(now);
    while (tapTimes.length && now - tapTimes[0] > 10_000) tapTimes.shift();
    if (tapTimes.length >= 8 && !shyActive(now)) {
      tapTimes.length = 0;
      startShy(now);
      // The shy line outranks the tap's own answer below.
      lastTapAt = now;
      settleAchievements();
      return;
    }
    const double = now - lastTapAt < DOUBLE_TAP_MS;
    lastTapAt = now;
    // A tap during a play session always goes to the toy, so the session ends
    // with its own summary instead of being read as a second pat.
    if (!double || toy) {
      tapReaction(pressRegion, now);
      settleAchievements();
      return;
    }
    activity();
    showHearts();
    playAction('wave');
    awardAffinity('doubleTap');
    bumpAchievement('doubleTaps');
    // After the action: starting one clears whatever bubble was on screen.
    say(drawSmartLine('double') ?? karinaLine(0.4) ?? liteT('lite.pet.doubleTap'), 2400);
    settleAchievements();
  }
  window.addEventListener('mouseup', (event) => {
    // The release position is part of the gesture, not just the end of it: when the
    // pointer stopped before letting go, this sample is the still tail that tells
    // `throwRelease` the pet was placed rather than thrown.
    //
    // A synthetic mouse-up carries no coordinates — and `screenX` would default to
    // 0 rather than to "unknown" — so it is only sampled when there is a real press
    // and a real position, or it would read as a flick into the top-left corner.
    if (pressed && Number.isFinite(event?.screenX) && Number.isFinite(event?.screenY)) {
      sampleDrag(event.screenX, event.screenY);
    }
    release();
  });
  canvas.addEventListener('contextmenu', (event) => {
    event.preventDefault();
    if (hit(event.offsetX, event.offsetY)) window.api.showContextMenu();
  });

  void window.api.getConfig().then((cfg) => {
    applyConfig(cfg);
    window.api.onConfigChanged(applyConfig);
    window.api.onUpdateState(announceUpdate);
    // Let the pet settle on screen before it talks to the network.
    window.setTimeout(() => {
      if (config?.updateAutoCheck === false) return;
      void checkForUpdates();
    }, 9000);
    // Clear any weather hold a previous renderer left behind, then one
    // weather moment after every startup, once she has settled.
    window.api.karinaWeatherActive?.(false);
    // Owed from boot: pending before the first attempt, so a drag or a
    // perch in the first seconds cannot kill the startup moment.
    startupWeatherPending = true;
    window.setTimeout(() => void startWeather('startup'), 6000);
    scheduleFrame();
  }).catch((error) => {
    (window as unknown as Record<string, unknown>).__petError = `config: ${String(error)}`;
    scheduleFrame();
  });
})();
