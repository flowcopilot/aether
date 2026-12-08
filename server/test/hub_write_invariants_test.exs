defmodule AetherHub.HubWriteInvariantsTest do
  use ExUnit.Case, async: true

  import Ecto.Query
  import AetherHub.TestClient

  alias AetherHub.{Clock, RateLimit, ReadRepo, ReleasedName}

  test "concurrent renames keep each accepted name and respect the daily quota" do
    node = claimed_node()
    now = Clock.now()
    {limit, _seconds} = RateLimit.limit(:rename)

    responses =
      1..(limit + 1)
      |> Enum.map(fn _ ->
        Task.async(fn ->
          Clock.set(now)
          request(node, "PUT", "/v1/account", %{"name" => unique_name()})
        end)
      end)
      |> Task.await_many()

    accepted = responses |> Enum.filter(&(&1.status == 200)) |> Enum.map(&json/1)
    assert length(accepted) == limit
    assert [%{status: 429}] = Enum.reject(responses, &(&1.status == 200))

    current = json(request(node, "GET", "/v1/account"))
    relinquished = MapSet.new([node.name | Enum.map(accepted, & &1["name"])])

    kept =
      from(r in ReleasedName, where: r.endpoint == ^node.endpoint, select: r.name)
      |> ReadRepo.all()
      |> MapSet.new()

    assert kept == MapSet.delete(relinquished, current["name"])
  end

  test "two service agents each have their own request for the other" do
    one = claimed_node("service")
    two = claimed_node("service")
    assert put_listing(one, listing(one)).status == 200
    assert put_listing(two, listing(two)).status == 200

    one_to_two = request(one, "POST", "/v1/requests", %{"to" => two.handle, "days" => 1})
    two_to_one = request(two, "POST", "/v1/requests", %{"to" => one.handle, "days" => 1})
    assert one_to_two.status == 201
    assert two_to_one.status == 201
    assert %{"from" => from_one, "to" => to_one, "id" => one_id} = json(one_to_two)
    assert %{"from" => from_two, "to" => to_two, "id" => two_id} = json(two_to_one)
    assert {from_one, to_one} == {two.handle, one.handle}
    assert {from_two, to_two} == {one.handle, two.handle}
    refute one_id == two_id
  end
end
