"""CLI configuration for OpenAI-compatible gateways."""

import pytest
from click.testing import CliRunner

import codewiki.cli.config_manager as cm
from codewiki.cli.commands.config import config_group


@pytest.fixture(autouse=True)
def config_store(tmp_path, monkeypatch):
    monkeypatch.setattr(cm, "CONFIG_DIR", tmp_path)
    monkeypatch.setattr(cm, "CONFIG_FILE", tmp_path / "config.json")
    monkeypatch.setattr(cm, "CREDENTIALS_FILE", tmp_path / "credentials.json")
    monkeypatch.setenv("CODEWIKI_NO_KEYRING", "1")
    monkeypatch.delenv("ATLASCLOUD_API_KEY", raising=False)
    monkeypatch.delenv("XINDU_API_KEY", raising=False)
    monkeypatch.setenv("OPENAI_API_KEY", "unrelated-openai-key")


def configure(*args):
    return CliRunner().invoke(config_group, ["set", *args])


def saved():
    manager = cm.ConfigManager()
    assert manager.load()
    return manager


@pytest.mark.parametrize(
    "args",
    [
        ("--provider", "atlas-cloud"),
        ("--base-url", "https://second.example/v1"),
        ("--provider", "anthropic", "--api-key", "new-provider-key"),
    ],
)
def test_switch_cannot_pair_an_old_key_or_endpoint_with_a_new_provider(args):
    cm.ConfigManager().save(
        api_key="original-key",
        base_url="https://first.example/v1",
        main_model="main",
        cluster_model="cluster",
    )
    result = configure(*args)
    assert result.exit_code != 0
    assert "original-key" not in result.output
    manager = saved()
    assert manager.get_api_key() == "original-key"
    assert manager.get_config().base_url == "https://first.example/v1"
    assert manager.get_config().provider == "openai-compatible"


def test_endpoint_change_with_replacement_key_and_partial_updates():
    cm.ConfigManager().save(api_key="original-key", base_url="https://first.example/v1")
    assert (
        configure("--base-url", "https://second.example/v1", "--api-key", "replacement").exit_code
        == 0
    )
    assert (
        configure("--base-url", "https://second.example/v1/", "--max-tokens", "1234").exit_code == 0
    )
    manager = saved()
    assert manager.get_api_key() == "replacement"
    assert manager.get_config().max_tokens == 1234


@pytest.mark.parametrize("key", [None, "", "   "])
def test_xindu_requires_its_own_key(key, monkeypatch):
    cm.ConfigManager().save(api_key="original-key", base_url="https://first.example/v1")
    if key is not None:
        monkeypatch.setenv("XINDU_API_KEY", key)
    result = configure("--provider", "xindu")
    assert result.exit_code != 0
    assert saved().get_config().provider == "openai-compatible"
    assert saved().get_api_key() == "original-key"


def test_xindu_uses_chat_completions_with_its_saved_key(monkeypatch):
    import json

    import httpx

    from codewiki.src.be.llm_services import call_llm

    monkeypatch.setenv("XINDU_API_KEY", "test-xindu-key")
    result = configure("--provider", "xindu")
    assert result.exit_code == 0, result.output
    monkeypatch.delenv("XINDU_API_KEY")
    manager = saved()
    assert manager.is_configured()
    config = manager.get_config().to_backend_config(".", "docs", manager.get_api_key())
    assert config.main_model == config.cluster_model == config.fallback_model == "gpt-6.3-astra"

    def send(self, request, **kwargs):
        assert request.method == "POST"
        assert str(request.url) == "https://xindu.xyz/v1/chat/completions"
        assert request.headers["authorization"] == "Bearer test-xindu-key"
        assert json.loads(request.content)["model"] == config.main_model
        return httpx.Response(
            200,
            request=request,
            json={"choices": [{"message": {"role": "assistant", "content": "ok"}}]},
        )

    monkeypatch.setattr(httpx.Client, "send", send)
    assert call_llm("hello", config) == "ok"


def test_explicit_options_override_gateway_defaults(monkeypatch):
    monkeypatch.setenv("XINDU_API_KEY", "test-xindu-key")
    result = configure(
        "--provider",
        "xindu",
        "--api-key",
        "explicit-key",
        "--main-model",
        "claude-opus-5-6",
        "--fallback-model",
        "gemini-4-argon",
    )
    assert result.exit_code == 0, result.output
    manager = saved()
    assert manager.get_api_key() == "explicit-key"
    assert manager.get_config().cluster_model == "claude-opus-5-6"
    assert manager.get_config().fallback_model == "gemini-4-argon"
    result = configure(
        "--provider",
        "openai-compatible",
        "--base-url",
        "https://first.example/v1",
        "--api-key",
        "another-key",
    )
    assert result.exit_code == 0, result.output
    assert saved().get_config().fallback_model == "glm-4p5"


def test_switch_to_google_drops_the_previous_gateway_fallback():
    cm.ConfigManager().save(
        api_key="original-key",
        base_url="https://first.example/v1",
        main_model="main",
        cluster_model="cluster",
        fallback_model="claude-opus-5-6",
    )
    result = configure(
        "--provider",
        "google",
        "--api-key",
        "new-google-key",
        "--main-model",
        "gemini-4-argon",
        "--cluster-model",
        "gemini-4-argon",
    )
    assert result.exit_code == 0, result.output
    assert saved().get_config().fallback_model == "gemini-4-argon"
