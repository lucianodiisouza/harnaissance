export interface Item {
  name: string;
  cents: number;
  qty: number;
}

export function totalCents(items: Item[]): number {
  return items.reduce((sum, i) => sum + i.cents * i.qty, 0);
}
