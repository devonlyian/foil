"""Stdio-only app-server fixture; never reads credentials or makes network requests."""
import json
import os
import sys

mode = os.path.basename(__file__)
trace = __file__ + '.trace'
signed_in = mode not in {'login', 'cancel-login', 'shared'}
handshake = []
if mode == 'live-0.172.0':
    with open(os.path.join(os.path.dirname(__file__), 'codex_0_172_handshake.jsonl'), encoding='utf-8') as capture:
        handshake = [json.loads(line) for line in capture]


def emit(**fields):
    print(json.dumps(fields), flush=True)


def event(method, **params):
    emit(method=method, params=params)


for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get('method')
    msg_id = msg.get('id')
    p = msg.get('params', {})
    # Tests match "method\n"; text mode would write CRLF on Windows.
    with open(trace, 'a', encoding='utf-8', newline='\n') as log:
        log.write((method or 'denial') + '\n')
    assert 'jsonrpc' not in msg
    if method == 'initialize':
        assert p['clientInfo']['name'] == 'foil'
        assert p['capabilities']['experimentalApi'] is True
        assert sys.argv[1:] == ['app-server']
        assert not os.listdir('.')
        if handshake:
            assert msg_id == handshake[0]['id']
            emit(**handshake[0])
        else:
            emit(id=msg_id, result={'userAgent': 'fixture'})
    elif method == 'initialized':
        assert msg_id is None
    elif method == 'account/read':
        assert p == {'refreshToken': False}
        if handshake:
            assert msg_id == handshake[-1]['id']
            for message in handshake[1:]:
                emit(**message)
        else:
            account = {'type': 'chatgpt'} if signed_in else {'type': 'apiKey'} if mode == 'shared' else None
            emit(id=msg_id, result={'account': account})
    elif method == 'account/login/start':
        assert p == {'type': 'chatgpt'}
        emit(id=msg_id, result={'type': 'chatgpt', 'loginId': 'login-id', 'authUrl': 'https://auth.openai.com/oauth/authorize?state=foil-fixture-key-do-not-log'})
        event('account/login/completed', loginId='another-login', success=False)
        if mode != 'cancel-login':
            signed_in = True
            event('account/login/completed', loginId='login-id', success=True)
            event('account/updated', authMode='chatgpt')
    elif method == 'account/login/cancel':
        assert p == {'loginId': 'login-id'}
        emit(id=msg_id, result={'status': 'canceled'})
    elif method == 'model/list':
        assert p['modelProvider'] == 'openai' and p['limit'] == 20 and p['includeHidden'] is False
        cursor = p.get('cursor')
        assert cursor is None or cursor == 'next-token'
        model = 'older-model' if cursor else 'selected-model'
        emit(id=msg_id, result={'data': [{'model': model, 'displayName': model, 'isDefault': not cursor}], 'nextCursor': None if cursor else 'next-token'})
    elif method == 'thread/start':
        if mode == 'exit':
            sys.exit(17)
        assert p['model'] == 'selected-model' and p['modelProvider'] == 'openai'
        assert p['ephemeral'] is True and p['isolatedDynamicTools'] is True
        assert p['environments'] == [] and p['dynamicTools'] == []
        assert p['sandbox'] == 'read-only' and p['approvalPolicy'] == 'never'
        assert 'selectedCapabilityRoots' not in p
        assert 'fixture musical request' not in json.dumps(p)
        result = {'thread': {'id': 'thread'}, 'model': p['model'], 'modelProvider': 'openai'}
        if mode not in {'missing-isolation', 'live-0.172.0'}:
            result['isolatedDynamicTools'] = True
        emit(id=msg_id, result=result)
    elif method == 'turn/start':
        assert p['threadId'] == 'thread' and p['input'][0]['type'] == 'text'
        assert p['input'][0]['text'].startswith('fixture musical request')
        assert p['outputSchema']['type'] == 'object'
        emit(id=msg_id, result={'turn': {'id': 'active-turn'}})
        event('item/completed', threadId='thread', turnId='other-turn', item={'type': 'agentMessage', 'text': 'wrong'})
        event('turn/completed', threadId='thread', turn={'id': 'other-turn', 'status': 'failed'})
        if mode == 'cancel-turn':
            continue
        if mode == 'account-changed':
            event('account/updated', authMode='apiKey')
            continue
        if mode == 'tool':
            emit(id='server-tool', method='item/tool/call', params={'threadId': 'thread', 'turnId': 'active-turn'})
            continue
        event('item/completed', threadId='thread', turnId='active-turn', item={'type': 'agentMessage', 'phase': 'commentary', 'text': 'ignore me'})
        event('thread/tokenUsage/updated', threadId='thread', turnId='active-turn', tokenUsage={'last': {'inputTokens': 17, 'outputTokens': 5}})
        event('item/completed', threadId='thread', turnId='active-turn', item={'type': 'agentMessage', 'phase': 'final_answer', 'text': '{"answer":42}'})
        event('turn/completed', threadId='thread', turn={'id': 'active-turn', 'status': 'completed'})
    elif method == 'turn/interrupt':
        assert p == {'threadId': 'thread', 'turnId': 'active-turn'}
        event('turn/completed', threadId='thread', turn={'id': 'active-turn', 'status': 'interrupted'})
        emit(id=msg_id, result={})
    else:
        assert msg_id == 'server-tool' and 'error' in msg
