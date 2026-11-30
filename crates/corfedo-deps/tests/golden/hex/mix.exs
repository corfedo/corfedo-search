defmodule App.MixProject do
  defp deps do
    [
      {:cowboy, "~> 2.10"},
      {:jason, "~> 1.4", only: :test}
    ]
  end
end
