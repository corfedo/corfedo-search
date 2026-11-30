import { formatTotal } from "./order-view";

test("formats euros and cents", () => {
  expect(formatTotal({ id: "A1", totalCents: 1205 })).toBe("A1: €12.05");
});
