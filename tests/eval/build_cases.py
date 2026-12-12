#!/usr/bin/env python3
"""Generate tests/eval/cases.jsonl.

Hand-written questions carry URL substrings I checked against the live snapshot (validate.py
re-checks them). Derived cases take a symbol straight from a page URL, so the target is
correct by construction. Nothing here is graded by a model.
"""
import json, random, re, sqlite3
from pathlib import Path

DB = Path.home() / '.cache/magpie-docs/official.sqlite'
OUT = Path(__file__).with_name('cases.jsonl')

# (product, kind, query, [url substrings, any one counts], must-appear text in target page)
H = [
 # nextjs
 ('nextjs','nl_en','invalidate cache for a path on demand',['functions/revalidatePath'],'revalidatePath'),
 ('nextjs','nl_en','invalidate cached data by tag',['functions/revalidateTag'],'revalidateTag'),
 ('nextjs','nl_en','redirect the user to another route from a server component',['functions/redirect'],'redirect'),
 ('nextjs','nl_en','read request cookies in a server component',['functions/cookies'],'cookies'),
 ('nextjs','concept','dynamic route segments and params',['file-conventions/dynamic-routes'],'[slug]'),
 ('nextjs','nl_en','configure remote image patterns',['next-config-js/images','components/image'],'remotePatterns'),
 ('nextjs','cli','next build --debug',['api-reference/cli/next'],'next build'),
 ('nextjs','nl_en','generate static params for dynamic routes at build time',['functions/generate-static-params'],'generateStaticParams'),
 ('nextjs','symbol','use client directive',['directives/use-client'],'use client'),
 ('nextjs','nl_en','show a 404 not found page from a component',['functions/not-found'],'notFound'),
 ('nextjs','zh','如何设置重定向 redirects',['next-config-js/redirects'],'redirects'),
 ('nextjs','zh','服务端读取环境变量',['environment-variables'],'NEXT_PUBLIC'),
 # redis
 ('redis','nl_en','set a key only if it does not exist with an expiration',['/commands/set/'],'NX'),
 ('redis','nl_en','add a member to a sorted set with score',['/commands/zadd/'],'ZADD'),
 ('redis','nl_en','read new messages from a stream as a consumer group member',['/commands/xreadgroup/'],'XREADGROUP'),
 ('redis','nl_en','atomically increment an integer counter',['/commands/incr/','/commands/incrby/'],'INCR'),
 ('redis','nl_en','how long until a key expires',['/commands/ttl/','/commands/pttl/'],'TTL'),
 ('redis','nl_en','publish a message to a channel',['/commands/publish/'],'PUBLISH'),
 ('redis','nl_en','number of items in a list',['/commands/llen/'],'LLEN'),
 ('redis','nl_en','incrementally iterate keys in the keyspace',['/commands/scan/'],'SCAN'),
 ('redis','zh','获取哈希里所有字段和值 HGETALL',['/commands/hgetall/'],'HGETALL'),
 ('redis','zh','设置键的过期时间 EXPIRE',['/commands/expire/'],'EXPIRE'),
 ('redis','cli','SET key value NX EX 10',['/commands/set/'],'NX'),
 ('redis','concept','redis streams consumer groups tutorial',['data-types/streams'],'consumer group'),
 # shopify
 ('shopify','nl_en','create a product with the admin graphql api',['mutations/productCreate'],'productCreate'),
 ('shopify','nl_en','format a number as money in liquid',['liquid/filters/money'],'money'),
 ('shopify','nl_en','create a webhook subscription',['mutations/webhookSubscriptionCreate'],'webhookSubscriptionCreate'),
 ('shopify','nl_en','adjust inventory quantities',['mutations/inventoryAdjustQuantities'],'inventoryAdjustQuantities'),
 ('shopify','nl_en','liquid cart object properties',['liquid/objects/cart'],'cart'),
 ('shopify','concept','render snippets in a theme',['architecture/snippets'],'snippets'),
 ('shopify','nl_en','create a metafield definition',['mutations/metafieldDefinitionCreate'],'metafieldDefinitionCreate'),
 ('shopify','nl_en','customer object fields in admin api',['objects/Customer'],'Customer'),
 ('shopify','nl_en','create an automatic free shipping discount',['discountAutomaticFreeShippingCreate'],'FreeShipping'),
 ('shopify','zh','创建商品 productCreate',['mutations/productCreate'],'productCreate'),
 # aistor
 ('aistor','cli','mc mb create bucket',['cli/mc-mb'],'mc mb'),
 ('aistor','nl_en','configure ldap identity provider',['settings/iam/ldap'],'ldap'),
 ('aistor','nl_en','install on kubernetes',['installation/kubernetes/install'],'kubernetes'),
 ('aistor','cli','mc batch start',['mc-batch-start'],'batch'),
 ('aistor','cli','mc table share remove',['mc-table-share-remove'],'share'),
 ('aistor','concept','erasure coding parity',['erasure'],'erasure'),
 # directus
 ('directus','nl_en','read items with the sdk',['guides/connect/sdk'],'readItems'),
 ('directus','nl_en','configure okta single sign on',['configure-okta'],'Okta'),
 ('directus','nl_en','build a realtime chat app',['build-a-realtime-chat-app'],'realtime'),
 ('directus','nl_en','publish an extension to the marketplace',['extensions/marketplace/publishing'],'marketplace'),
 ('directus','nl_en','proxy an external api in a custom endpoint',['proxy-an-external-api'],'proxy'),
 # python
 ('python','nl_en','get the installed version of a package metadata',['library/importlib.metadata'],'version'),
 ('python','nl_en','run coroutines concurrently with a task group',['library/asyncio-task'],'TaskGroup'),
 ('python','nl_en','time small code snippets',['library/timeit'],'timeit'),
 ('python','cli','python -m command line options -X',['using/cmdline'],'-X'),
 ('python','nl_en','parse command line arguments',['library/argparse'],'ArgumentParser'),
 ('python','nl_en','dataclass field default factory',['library/dataclasses'],'default_factory'),
 ('python','nl_en','serialize an object to json with indent',['library/json'],'indent'),
 ('python','nl_en','regular expression substitution',['library/re'],'re.sub'),
 ('python','nl_en','build a multipart mime email message',['library/email.mime'],'MIMEMultipart'),
 ('python','zh','异步任务组 asyncio TaskGroup',['library/asyncio-task'],'TaskGroup'),
 # rust
 ('rust','nl_en','iterator trait map and filter adaptors',['iter/trait.Iterator'],'Iterator'),
 ('rust','symbol','f64 primitive',['primitive.f64'],'f64'),
 ('rust','concept','ownership and borrowing rules',['/book/'],'ownership'),
 ('rust','concept','edition guide migration',['edition-guide'],'edition'),
 ('rust','concept','cargo build profiles',['/cargo/'],'profile'),
 ('rust','zh','所有权和借用',['/book/'],'ownership'),
 # typescript
 ('typescript','nl_en','keyof type operator',['2/keyof-types'],'keyof'),
 ('typescript','nl_en','narrowing with type guards',['2/narrowing'],'narrowing'),
 ('typescript','nl_en','generic constraints',['2/generics'],'extends'),
 ('typescript','nl_en','typescript 4.2 release notes',['release-notes/typescript-4-2'],'4.2'),
 ('typescript','concept','declaration files by example',['declaration-files/by-example'],'declaration'),
 ('typescript','zh','泛型约束',['2/generics'],'extends'),
 # claude (Claude Code)
 ('claude','nl_en','permission rules allow and deny tools',['/permissions'],'deny'),
 ('claude','nl_en','scheduled routines',['/routines'],'routine'),
 ('claude','nl_en','configure hooks that run on tool use',['/hooks'],'hook'),
 ('claude','nl_en','add an mcp server',['/mcp'],'mcp'),
 ('claude','nl_en','jetbrains ide plugin',['/jetbrains'],'JetBrains'),
 ('claude','nl_en','project memory CLAUDE.md files',['/memory'],'CLAUDE.md'),
 ('claude','zh','权限设置 允许 拒绝',['/permissions'],'deny'),
 # claude-api
 ('claude-api','nl_en','upload files to the files api',['build-with-claude/files'],'Files API'),
 ('claude-api','nl_en','prompt caching cache_control',['prompt-caching'],'cache_control'),
 ('claude-api','nl_en','define tools for tool use',['tool-use'],'tool'),
 ('claude-api','nl_en','migration guide for fable 5.2',['fable-5-2/migration-guide'],'migrat'),
 ('claude-api','nl_en','use claude in microsoft foundry',['claude-in-microsoft-foundry'],'Foundry'),
 ('claude-api','nl_en','stream messages with server sent events',['streaming'],'stream'),
 ('claude-api','nl_en','batch processing requests',['batch'],'batch'),
 # codex
 ('codex','nl_en','git worktrees for parallel tasks',['environments/git-worktrees'],'worktree'),
 ('codex','nl_en','pricing and plans',['/pricing'],'price'),
 ('codex','nl_en','plugin security hardening',['security/plugin/security-hardening'],'plugin'),
 ('codex','nl_en','slash commands in the developer cli',['developer-commands'],'command'),
 ('codex','nl_en','AGENTS.md instructions file',['agents'],'AGENTS.md'),
 # antigravity
 ('antigravity','nl_en','sdk personas',['sdk/personas'],'persona'),
 ('antigravity','nl_en','at mentions of files',['at-mentions'],'@'),
 ('antigravity','nl_en','cli context command',['cli/commands/context'],'context'),
 ('antigravity','nl_en','eclipse extension',['ide/extensions/eclipse'],'Eclipse'),
 ('antigravity','nl_en','sdk overview',['sdk/overview'],'SDK'),
 # deepseek
 ('deepseek','nl_en','speech recognition asr api',['api/asr'],'asr'),
 ('deepseek','nl_en','create a chat message',['api/create-message'],'message'),
 ('deepseek','nl_en','generate a conversation title',['guides/conversation_title'],'title'),
 ('deepseek','nl_en','json output mode',['guides/json_mode'],'json'),
 ('deepseek','nl_en','context caching',['guides/kv_cache'],'cache'),
 ('deepseek','nl_en','function calling tool calls',['guides/function_calling','guides/tool_calls'],'function'),
 # jev
 ('jev','symbol','NoulQuestion',['interfaces/NoulQuestion'],'NoulQuestion'),
 ('jev','nl_en','run parallel questions cookbook',['cookbooks/parallel_questions'],'parallel'),
 ('jev','nl_en','python sdk response types',['sdk/python/api/types/responses'],'response'),
 ('jev','symbol','BoxCoordinates',['interfaces/BoxCoordinates'],'BoxCoordinates'),
 ('jev','symbol','WithResponse',['interfaces/WithResponse'],'WithResponse'),
]

NEG = [
 ('nextjs','revalidateEverythingNow'), ('redis','ZFROBNICATE'), ('shopify','productTeleport'),
 ('aistor','mc frobnicate'), ('python','asyncio.NonexistentThing'), ('rust','Iterator::teleport'),
 ('typescript','keyof-nonexistent-operator'), ('claude','zorbulate hooks'), ('claude-api','quantum_cache_control'),
 ('codex','flux capacitor mode'), ('antigravity','warpdrive persona'), ('deepseek','holographic_json_mode'),
 ('jev','ZorgQuestion'), ('directus','readItemsFromMars'), ('redis','HYPERSET'),
]

# derived: (product, regex over url, symbol extractor, must extractor)
def derived(db):
    rnd = random.Random(11)
    out = []
    def pick(site, pat, n, q):
        urls = [r[0] for r in db.execute('SELECT url FROM pages WHERE site=? AND listed', (site,)) if re.search(pat, r[0])]
        for u in rnd.sample(urls, min(n, len(urls))):
            out.append((site, 'symbol', q(u), [u], q(u)))
    pick('nextjs', r'api-reference/functions/[A-Za-z]+$', 8, lambda u: u.rsplit('/', 1)[1])
    pick('redis', r'/commands/[a-z]+/index\.html\.md$', 8, lambda u: u.split('/commands/')[1].split('/')[0].upper())
    pick('shopify', r'admin-graphql/latest/mutations/[A-Za-z]+\.md$', 6, lambda u: u.rsplit('/', 1)[1][:-3])
    pick('shopify', r'liquid/filters/[a-z_]+\.md$', 5, lambda u: u.rsplit('/', 1)[1][:-3])
    pick('python', r'/library/[a-z_.]+\.html$', 8, lambda u: u.rsplit('/', 1)[1][:-5])
    pick('aistor', r'reference/cli/mc-[a-z-]+/$', 5, lambda u: u.rstrip('/').rsplit('/', 1)[1].replace('-', ' '))
    pick('rust', r'/std/[a-z0-9_]+/index\.html$', 4, lambda u: u.rsplit('/', 2)[1])
    return out

def main():
    db = sqlite3.connect(DB.as_uri() + '?mode=ro', uri=True)
    cases = []
    for p, kind, q, expect, must in H + derived(db):
        cases.append(dict(product=p, kind=kind, query=q, expect=expect, must=must))
    for p, q in NEG:
        cases.append(dict(product=p, kind='negative', query=q, expect=[], must=''))
    OUT.write_text(''.join(json.dumps(c, ensure_ascii=False) + '\n' for c in cases))
    print(len(cases), 'cases')

if __name__ == '__main__':
    main()
