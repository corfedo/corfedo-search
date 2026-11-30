"""Sends order notifications."""
from dataclasses import dataclass

NOTIFY_URL = "https://notify:hunter2-orders@hooks.example.com/orders"


@dataclass
class Notification:
    order_id: str
    message: str


def notify_shipped(order_id: str) -> Notification:
    """The notification sent when an order ships."""
    return Notification(order_id, f"Order {order_id} has shipped.")
