// Shell actor bounds, the Meta window frame, and the monitor work area use stage coordinates.
export function panelPosition([x, y], [w, h], frame, area) {
    const below = area.y + area.height - (y + h) >= y - area.y;
    const clamp = (value, origin, room) =>
        Math.round(Math.max(origin, Math.min(value, origin + Math.max(0, room))));
    return [
        clamp(x + w - frame.width, area.x, area.width - frame.width),
        clamp(below ? y + h + 4 : y - frame.height - 4, area.y, area.height - frame.height),
    ];
}
