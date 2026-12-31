// ============================================================================
// Pet packs — a user-imported character, drawn from its own sprite sheet.
//
// A pack is one folder: `petpack.json` (the PetDefinition in
// src/shared/petpack-types.ts) plus the sheet it points at. Rust installs and
// validates it (src-tauri/src/petpack.rs); this file is only the arithmetic the
// pet window needs every frame — which animation a state means, which slot of
// that animation is on screen, and which rectangle of the sheet that slot is.
//
// Pure and unit-testable: a global script like lite-gait.ts / lite-summary.ts.
// A pack that does not answer (no `idle`, an empty frame list, art that failed to
// load) has to fall back to Bulu rather than draw nothing, so every function here
// returns null or a sane default instead of throwing.
// ============================================================================

/** Which animation a pet state wants, before the pack's own fallback chain. */
function litePackStateName(state: string): string {
  // `held` (dragged / about to be launched) and `thrown` (airborne) are states a
  // pack may answer with its own dangling pose; packs that do not declare them
  // fall back in `litePackAnimationName` below.
  return state === 'walk' ? 'walk' : state === 'sleep' ? 'sleep' : state === 'click' ? 'click'
    : state === 'held' ? 'held' : state === 'thrown' ? 'thrown' : 'idle';
}

/** One animation of a pack, or null when the pack does not declare it. */
function litePackAnimation(pack: PetDefinition | null | undefined, name: string): PetPackAnimation | null {
  const animation = pack?.animations?.[name];
  if (!animation || !Array.isArray(animation.frames) || !animation.frames.length) return null;
  return animation;
}

/**
 * The animation a pack can actually play for `name`.
 *
 * Falls back to `idle` and then to the first declared animation: a pack that only
 * ships a walk cycle still shows something while it naps, which beats an empty
 * window. Returns null only when the pack declares no usable animation at all.
 */
function litePackAnimationName(pack: PetDefinition | null | undefined, name: string): string | null {
  if (litePackAnimation(pack, name)) return name;
  // A pack with no held/thrown pose keeps kicking its walk cycle while carried,
  // which is what every pack did before those states existed.
  if ((name === 'held' || name === 'thrown') && litePackAnimation(pack, 'walk')) return 'walk';
  if (litePackAnimation(pack, 'idle')) return 'idle';
  const declared = Object.keys(pack?.animations ?? {}).find(entry => !!litePackAnimation(pack, entry));
  return declared ?? null;
}

/**
 * Which entry of `anim.frames` is on screen after `elapsedMs` of this animation.
 *
 * `elapsedMs` is measured from the moment the animation started, so a walk starts
 * on its own first frame rather than wherever a wall clock happened to be — the
 * same rule the gait uses for the built-in pet.
 */
function litePackFrameIndex(anim: PetPackAnimation, elapsedMs: number): number {
  const frames = anim.frames.length;
  if (frames <= 1) return 0;
  const fps = Number(anim.fps) > 0 ? Number(anim.fps) : 8;
  const ticks = Math.max(0, Number(elapsedMs) || 0) / 1000 * fps;
  const step = Math.floor(ticks);
  return anim.loop === false ? Math.min(step, frames - 1) : step % frames;
}

/**
 * Source rectangle of one frame of the sheet.
 *
 * Frame numbers run left to right, then top to bottom (`columns` per row), the
 * same reading order the built-in atlases use.
 */
function litePackFrameRect(
  pack: PetDefinition,
  slot: number,
): { x: number; y: number; w: number; h: number } {
  const { frameWidth, frameHeight, columns } = pack.sprite;
  const perRow = Math.max(1, Math.floor(columns));
  const index = Math.max(0, Math.floor(slot));
  return {
    x: (index % perRow) * frameWidth,
    y: Math.floor(index / perRow) * frameHeight,
    w: frameWidth,
    h: frameHeight,
  };
}

/**
 * Fps of a pack's walk animation, or 0 when it has none.
 *
 * The window has to move at the speed the legs claim to cover, so the glide speed
 * is derived from this rather than from Bulu's hard-coded stride: a pack whose
 * walk runs at 12 fps walks one and a half times as fast as the built-in 8 fps.
 */
function litePackWalkFps(pack: PetDefinition | null | undefined): number {
  const walk = litePackAnimation(pack, 'walk');
  if (!walk) return 0;
  return Number(walk.fps) > 0 ? Number(walk.fps) : 8;
}

/** The window edges a pet can drape itself over (perch.rs picks one). */
type LitePerchEdge = 'top' | 'bottom' | 'left' | 'right';

/**
 * The perch animation a pack declares for `edge`, or null.
 *
 * A pack opts into draping over window edges by declaring `perch-top`,
 * `perch-bottom` and `perch-side` (the side pose peeks out from the left
 * edge as drawn; the right edge is its mirror). All three are required:
 * a pack missing one keeps the old sit-on-the-top-edge perch, so the pose
 * never changes to an edge the art cannot answer.
 */
function litePackPerchAnimation(
  pack: PetDefinition | null | undefined,
  edge: string,
): string | null {
  if (!litePackAnimation(pack, 'perch-top') || !litePackAnimation(pack, 'perch-bottom')
      || !litePackAnimation(pack, 'perch-side')) return null;
  return edge === 'top' ? 'perch-top'
    : edge === 'bottom' ? 'perch-bottom'
    : edge === 'left' || edge === 'right' ? 'perch-side'
    : null;
}

/**
 * Where the window edge crosses a perch frame, as frame fractions.
 *
 * The pack declares it per animation (`anchorX`/`anchorY`); a pose that
 * omits it anchors at its centre-bottom-ish default rather than failing.
 * `mirrored` flips the x fraction for the right-edge mirror of the side pose.
 */
function litePackPerchAnchor(
  pack: PetDefinition | null | undefined,
  name: string,
  mirrored: boolean,
): { x: number; y: number } {
  const animation = litePackAnimation(pack, name);
  const clamp01 = (value: unknown, fallback: number) => {
    const number = Number(value);
    return Number.isFinite(number) ? Math.max(0, Math.min(1, number)) : fallback;
  };
  const x = clamp01(animation?.anchorX, 0.5);
  return { x: mirrored ? 1 - x : x, y: clamp01(animation?.anchorY, 0.62) };
}

/**
 * Where a shy hide happens: a window perch edge, a screen side edge
 * (perch.rs announces those as `screen:left` / `screen:right`), the
 * taskbar seat, or no frame. Window and screen side edges hide in
 * opposite directions — behind the window is outside it, behind the
 * screen edge is off-screen — so they are distinct modes.
 */
type LiteShyMode = LitePerchEdge | 'screen-left' | 'screen-right' | 'taskbar' | 'ground';

/** Shy-hide timing: slide in, hold, then peek out in two stages. */
const LITE_SHY_SLIDE_MS = 400;
const LITE_SHY_HOLD_MS = 2500;
const LITE_SHY_PEEK_MS = 500;
const LITE_SHY_TOTAL_MS = LITE_SHY_SLIDE_MS + LITE_SHY_HOLD_MS + LITE_SHY_PEEK_MS;

/**
 * How hidden she is `elapsedMs` into a shy hide: 0 fully out, 1 fully
 * tucked behind the frame. Slides in over 0.4 s, holds 2.5 s, then peeks
 * out in two stages — partway, a pause to look, then the rest — over
 * 0.5 s. Past the total she is simply out again.
 */
function liteShyDepth(elapsedMs: number): number {
  const elapsed = Math.max(0, Number(elapsedMs) || 0);
  const ease = (t: number) => 1 - (1 - Math.max(0, Math.min(1, t))) ** 2;
  if (elapsed < LITE_SHY_SLIDE_MS) return ease(elapsed / LITE_SHY_SLIDE_MS);
  const peekAt = LITE_SHY_SLIDE_MS + LITE_SHY_HOLD_MS;
  if (elapsed < peekAt) return 1;
  const peek = elapsed - peekAt;
  // Stage one: out to 45% hidden. Stage two, after a short look: the rest.
  if (peek < 180) return 1 - 0.55 * ease(peek / 180);
  if (peek < 320) return 0.45;
  return 0.45 * (1 - ease((peek - 320) / (LITE_SHY_PEEK_MS - 320)));
}

/**
 * Slide offset, clip rectangle and mirror for a shy hide at `depth`, in
 * the pet window's 300x300 logical canvas. The perch anchor — where
 * perch.rs put the frame edge — is the canvas point (150, 210) for every
 * edge, so the clip line is that edge itself. `dx` is the final canvas
 * slide (the caller converts it to draw coordinates for the mirror);
 * offsets scale with the drawn sprite size, so petScale never changes
 * how much of her peeks out. The pet window itself is glued to the
 * frame by perch.rs, so a window move carries sprite and clip together
 * and the line never drifts.
 *
 * Side edges: the perch-side art is drawn peeking from behind a vertical
 * cut at its anchor — flat cut and gripping hands at the anchor, rounded
 * hood, face and body on the other side (alpha spans roughly
 * anchorX-0.02 .. anchorX+0.45 of the frame width). Perched normally she
 * drapes over the visible face (window interior / on-screen), cut at the
 * edge. Hiding has to put the rounded side on the peek side and the cut
 * behind the frame, or all that shows is a flat-severed strip:
 *
 * - Window edge: she flips around the edge line to behind the window
 *   (`mirrored` is the opposite of the perch mirror) and slides towards
 *   the window interior; the clip keeps only the outside, so half a
 *   face, one ear and the body side peek around the frame.
 * - Screen edge: behind the edge is off-screen, so no flip — she slides
 *   outwards and the clip keeps only the on-screen side. (Clipping the
 *   outside here, as 0.7.8 did, kept exactly the off-screen part and
 *   she vanished whole.)
 *
 * The slide is sized from the art: at depth 1 the exposed alpha is
 * about 0.35 of the frame width — one eye and an ear clear of the line,
 * the other eye, nose and hands behind it. `mirrored: null` keeps the
 * perch mirror (top/bottom/taskbar/ground never flip).
 *
 * On the ground there is no frame to hide behind: no slide, no clip —
 * the caller plays an in-place cover-face squash instead.
 */
function liteShyGeometry(
  mode: LiteShyMode,
  depth: number,
  width: number,
  height: number,
): {
  dx: number; dy: number;
  clip: { x: number; y: number; w: number; h: number } | null;
  mirrored: boolean | null;
} {
  const amount = Math.max(0, Math.min(1, Number(depth) || 0));
  const slide = 0.11 * width * amount;
  switch (mode) {
    case 'top':
    case 'bottom':
      // Duck down behind the edge: ears and eyes stay above the line.
      return { dx: 0, dy: 0.16 * height * amount, clip: { x: 0, y: 0, w: 300, h: 210 }, mirrored: null };
    case 'taskbar':
      // The seat pose is taller above its anchor; sink a little deeper.
      return { dx: 0, dy: 0.2 * height * amount, clip: { x: 0, y: 0, w: 300, h: 210 }, mirrored: null };
    case 'left':
      // Behind the window's left edge: flip, slide right (into the
      // window), keep only what is left of the line.
      return { dx: slide, dy: 0, clip: { x: 0, y: 0, w: 150, h: 300 }, mirrored: true };
    case 'right':
      return { dx: -slide, dy: 0, clip: { x: 150, y: 0, w: 150, h: 300 }, mirrored: false };
    case 'screen-left':
      // Behind the screen's left edge is off-screen: slide left, keep
      // only what is right of the line (on screen).
      return { dx: -slide, dy: 0, clip: { x: 150, y: 0, w: 150, h: 300 }, mirrored: false };
    case 'screen-right':
      return { dx: slide, dy: 0, clip: { x: 0, y: 0, w: 150, h: 300 }, mirrored: true };
    default:
      return { dx: 0, dy: 0, clip: null, mirrored: null };
  }
}
