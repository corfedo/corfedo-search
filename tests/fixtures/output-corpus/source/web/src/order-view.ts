import leftPad from "left-pad";

export interface OrderSummary {
  id: string;
  totalCents: number;
}

/** Formats an order total for the order list. */
export function formatTotal(order: OrderSummary): string {
  const euros = Math.floor(order.totalCents / 100);
  const cents = leftPad(String(order.totalCents % 100), 2, "0");
  return `${order.id}: €${euros}.${cents}`;
}

export class OrderList {
  constructor(private readonly orders: OrderSummary[]) {}

  render(): string[] {
    return this.orders.map(formatTotal);
  }
}
