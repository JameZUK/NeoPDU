// The PDU's clock, as the browser sees it. Times from the PDU (when it last read its relay boards, when an outlet
// switched, when something was last seen) are compared with this, not with the browser's own clock: a PDU whose
// clock is off (no time server answering) would otherwise look minutes behind, or show times in the future.
// The live stream sets the offset from each state event's `now` (the PDU's clock as it sent the event).
let offset = 0;

/** Seconds the PDU's clock is ahead of the browser's (negative: behind). */
export function setPduNow(pduNow: number) {
  offset = pduNow - Date.now() / 1000;
}

/** The PDU's time now (Unix seconds). */
export function pduNow() {
  return Date.now() / 1000 + offset;
}
