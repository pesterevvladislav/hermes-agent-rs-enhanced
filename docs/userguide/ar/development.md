<div dir="rtl">

# التطوير

هذه الصفحة موجهة إلى من يغيّر الشيفرة المصدرية. تعرض بنية المشروع، وتطبيقات العميل، والفحوص المطلوبة قبل طلب السحب (pull request).

## البناء والفحص

تحتاج إلى Rust وCargo. وتحتاج تطبيقات العميل أيضًا إلى Node.js 20 أو أحدث، وإلى npm وpnpm.

</div>

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

<div dir="rtl">

## بنية الشيفرة المصدرية

توجد حزم Rust في `crates/`&lrm;. لا يذكر الجدول البادئة `hermes-`&lrm;.

| الحزم | الغرض |
|---|---|
| `cli`، `file-search` | الأوامر، وواجهة الطرفية، والبحث باستخدام `@` |
| `agent`، `intelligence` | حلقة الوكيل، والمزوّدون، واختيار النموذج، والسياق، والذاكرة |
| `core`، `config` | الأنواع المشتركة، والأخطاء، والسمات (traits)، والإعدادات |
| `tools`، `environments`، `skills` | الأدوات، والموافقات، والطرفيات، والمهارات |
| `gateway`، `server`، `cron` | تطبيقات المراسلة، وHTTP، وWebSocket، والجدولة |
| `mcp`، `acp`، `bus`، `transport` | البروتوكولات ونقل الرسائل |
| `eval`، `parity-tests`، `telemetry` | قياسات الأداء، والمقارنة بالنسخة المرجعية، وOpenTelemetry وPrometheus |

السمات الرئيسية هي `LlmProvider` و`ToolHandler` و`PlatformAdapter` و`TerminalBackend` و`MemoryProvider` و`AgentService`. يمكن أن تكون استدعاءات الأدوات بتنسيق Hermes أو Anthropic أو OpenAI أو Qwen أو Llama أو DeepSeek. ويستطيع Hermes أيضًا أن يتعرّف على التنسيق بنفسه.

محوّلات تطبيقات المراسلة هي ميزات Cargo في الحزمة `hermes-gateway`. لاختبار أحدها، فعّل ميزته:

</div>

```bash
cargo test -p hermes-gateway --features telegram
```

<div dir="rtl">

## تطبيقات العميل

تبدأ كل كتلة أوامر من المجلد الجذر للمستودع. تبحث التطبيقات وحزمة SDK عن الخادم على المنفذ 8787، لذلك شغّله بالأمر `hermes-rs serve --port 8787`. يستخدم الخادم الوسيط billion-context المنفذ نفسه: لا تشغّل الاثنين معًا عليه.

تستخدم لوحة الويب React وVite. ويرسل خادم التطوير الخاص بها طلبات &lrm;`/api` إلى هذا المنفذ:

</div>

```bash
cd apps/dashboard
npm install
npm run dev
```

<div dir="rtl">

تطبيق الويب وتطبيق Electron لأنظمة Linux وmacOS وWindows مشروع واحد. راجع أيضًا [قائمة فحص Electron](../../../apps/web-app/electron/TAURI_PARITY.md).

</div>

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # تطبيق الويب
pnpm dev:desktop   # تطبيق Electron
pnpm dist:linux    # حزمة لنظام Linux، ويوجد أيضًا dist:mac وdist:win
```

<div dir="rtl">

يستخدم تطبيق الهاتف React Native وExpo. ويعرض الجلسات والإجابات مباشرةً:

</div>

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # محاكي iOS
pnpm android   # محاكي Android
pnpm start     # تطبيق Expo Go
```

<div dir="rtl">

## حزمة SDK للبروتوكول

تصل حزمة TypeScript SDK محررًا أو عميلًا آخر بالبرنامج. يحتاج الأمران الأخيران إلى خادم قيد التشغيل:

</div>

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

<div dir="rtl">

## قبل طلب السحب

1. اقرأ [قواعد السلوك](../../../CODE_OF_CONDUCT.md). تشرح كيف تكتب الإيداع (commit) وكيف تُبقي المفاتيح والبيانات الشخصية خارجه.
2. نفّذ الأوامر الأربعة المذكورة في بداية هذه الصفحة.
3. شغّل سكربتات الأجزاء التي غيّرتها:

| السكربت في `scripts/ci/`&lrm; | ما يفحصه |
|---|---|
| `smoke.sh` | بناء نسخة الإصدار |
| `keypath-e2e.sh` | السيناريوهات الرئيسية |
| `protocol-sdk-check.sh` | حزمة SDK للبروتوكول |
| `protocol-e2e-local.sh` | حزمة SDK مع خادم محلي. يشغّل السكربت الخادم ويوقفه بنفسه. |
| `protocol-matrix-check.sh` | تطابق البروتوكول في Rust وTypeScript وتطبيق الهاتف |
| `electron-check.sh` | تطبيق Electron |
| `mobile-check.sh` | تطبيق الهاتف |

بعد تغيير لوحة الويب، نفّذ `npm run build` في `apps/dashboard`. وتصف [ملاحظات CI/CD](../../../CI_CD_RUNBOOK.md) إصدار تطبيقات العميل.

## الأصل والترخيص

يعتمد المشروع على [Hermes Agent](https://github.com/NousResearch/hermes-agent) من [Nous Research](https://nousresearch.com)، وعلى [نسخة Rust](https://github.com/Lumio-Research/hermes-agent-rs) من Lumio Research. النسخة المرجعية هي [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13)، والإيداع `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

الترخيص: [Unlicense](../../../LICENSE).

---

[المحتويات](README.md)

</div>
