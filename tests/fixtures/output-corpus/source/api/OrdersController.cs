namespace Orders.Api;

/// <summary>Serves orders to partners.</summary>
public sealed class OrdersController
{
    private readonly IOrderStore store;

    public OrdersController(IOrderStore store) => this.store = store;

    public OrderDto? Get(string id) => store.Find(id) is { } order ? new OrderDto(order.Id, order.TotalCents) : null;
}

public interface IOrderStore
{
    Order? Find(string id);
}

public sealed record Order(string Id, long TotalCents);
public sealed record OrderDto(string Id, long TotalCents);
