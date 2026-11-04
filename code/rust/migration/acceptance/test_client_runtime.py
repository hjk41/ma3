"""Rust client subprocess contracts: no shell input is ever executed."""
import json,os,subprocess
from pathlib import Path

ROOT=Path(__file__).resolve().parents[4]

def gate(tmp_path,payload):
    env={k:v for k,v in os.environ.items() if not k.startswith(('MA3_','DASHSCOPE_','DEEPSEEK_'))}
    env.update({'MA3_HOOK_STATE_DIR':str(tmp_path/'state'),'MA3_HOOK_LOG':str(tmp_path/'hook.jsonl'),
                'MA3_EMBEDDING_DIM':'384','MA3_DATABASE_URL':'this-is-not-a-server-database'})
    binary=Path(os.environ.get('MA3_ACCEPTANCE_BINARY',str(ROOT/'target/debug/ma3')))
    result=subprocess.run([str(binary),'gate'],input=json.dumps(payload,ensure_ascii=False),text=True,
                          capture_output=True,env=env,timeout=5)
    assert result.returncode==0,result.stderr
    return json.loads(result.stdout)

def test_gate_handles_long_utf8_commands_and_ignores_server_configuration(tmp_path):
    result=gate(tmp_path,{'hook_event_name':'beforeShellExecution','session_id':'unicode-session',
                          'command':'touch '+('汉'*100)})
    assert result['permission']=='deny'
    rows=[json.loads(line) for line in (tmp_path/'hook.jsonl').read_text().splitlines()]
    assert rows and rows[-1]['result']=='deny_once'

def test_gate_context_event_allows_same_session_utf8_command(tmp_path):
    result=gate(tmp_path,{'hook_event_name':'afterMCPExecution','session_id':'context-session',
                          'tool_name':'mcp__ma3__ma3_context'})
    assert result['permission']=='allow'
    result=gate(tmp_path,{'hook_event_name':'beforeShellExecution','session_id':'context-session',
                          'command':'touch '+('汉'*100)})
    assert result['permission']=='allow'
