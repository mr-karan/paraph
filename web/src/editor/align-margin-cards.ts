export interface MarginCard {
  id: string;
  desiredTop: number;
  height: number;
}

export function alignMarginCards(measured: MarginCard[], activeId: string | null, minTop = 12) {
  const cards = [...measured]
    .sort((a, b) => a.desiredTop - b.desiredTop || Number(b.id === activeId) - Number(a.id === activeId))
    .map((card) => ({ ...card, top: Math.max(minTop, card.desiredTop) }));
  const minGap = 10;
  const active = cards.findIndex((card) => card.id === activeId);

  let next = cards[active];
  for (const card of cards.slice(0, Math.max(0, active)).reverse()) {
    if (next) card.top = Math.min(card.top, next.top - card.height - minGap);
    next = card;
  }

  let bottom = minTop - minGap;
  for (const card of cards) {
    card.top = Math.round(Math.max(card.top, bottom + minGap));
    bottom = card.top + card.height;
  }
  return cards;
}
