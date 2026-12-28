<div dir="rtl">

# التكاملات

تشرح هذه الصفحة كيف تصل Hermes ببرامج أخرى: عبر HTTP، أو MCP، أو محرر، أو تطبيقات المراسلة، أو سكربتاتك الخاصة.

## تشغيل واجهة HTTP API

</div>

```bash
hermes-rs serve                         # واجهة API والبوابة والجدولة
hermes-rs serve --no-gateway            # واجهة API والجدولة
hermes-rs serve --no-gateway --no-cron  # واجهة API فقط
```

<div dir="rtl">

يستمع الخادم على العنوان `127.0.0.1:3000`. ويغيّر الخياران &lrm;`--host` و&lrm;`--port` هذا العنوان. يحتاج أي مضيف آخر إلى مفتاح في `HERMES_HTTP_API_KEY`، وإلا فلن يبدأ الخادم. ترسل البرامج العميلة هذا المفتاح بالشكل `Authorization: Bearer KEY`.

تستخدم [لوحة الويب وتطبيقات العميل](development.md#تطبيقات-العميل) هذه الواجهة.

## ربط الأدوات عبر MCP

أضف الخادم إلى `config.yaml`:

</div>

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

<div dir="rtl">

يعرض الأمر &lrm;`/mcp` الخوادم وأدواتها. ويقرأ الأمر &lrm;`/reload_mcp` الإعدادات من جديد.

يفعل الأمر `hermes-rs mcp serve` العكس: يتيح أدوات Hermes للبرامج الأخرى.

## ربط محرر

يشغّل الأمر `hermes-rs acp start` بروتوكول [Agent Client Protocol](https://agentclientprotocol.com) للمحررات التي تدعمه.

## اختيار مكان تنفيذ الأوامر

تُنفَّذ أوامر الوكيل على حاسوبك افتراضيًا. ويمكنك نقلها إلى مكان آخر:

</div>

```yaml
terminal:
  backend: docker
  timeout: 120
```

<div dir="rtl">

يقبل الإعداد `backend` القيم `local` أو `docker` أو `ssh` أو `daytona` أو `modal` أو `singularity`. وقيمة `timeout` بالثواني.

## تشغيل سكربت خاص بك عند حدث

يستطيع Hermes أن يشغّل أمرك قبل إرسال طلب إلى النموذج، وقبل استدعاء أداة وبعده، وعند بداية الجلسة، وعند وصول رسالتك:

</div>

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

<div dir="rtl">

يعمل الخطاف `pre_llm_call` مرة واحدة في كل جولة، ويشمل ذلك الوكلاء الفرعيين، ولا يشمل المراجعات في الخلفية. ويجيب السكربت بصيغة JSON:

| الإجابة | النتيجة |
|---|---|
| &lrm;`{"context": "TEXT"}`&lrm; | يضيف النص إلى الرسالة |
| &lrm;`{"decision": "block", "reason": "TEXT"}`&lrm; | يوقف الجولة ويعرض السبب |

## ربط تطبيقات مراسلة أخرى

يحتوي البرنامج على محوّلات لكل من Telegram وDiscord وSlack وWhatsApp وSignal وMatrix وMattermost وDingTalk وFeishu وWeCom وWeixin وQQ وBlueBubbles والبريد الإلكتروني وSMS وHome Assistant. ويساعدك الأمر `hermes-rs gateway setup` على إعدادها. لا يشرح هذا الدليل بالتفصيل إلا [Telegram](telegram.md).

## ربط خدمة ذاكرة

يصل الأمر `hermes-rs memory setup` البرنامج بإحدى هذه الخدمات: Byterover أو Hindsight أو Holographic أو Honcho أو Mem0 أو OpenViking أو RetainDB أو Supermemory.

---

[المحتويات](README.md) · التالي: [التطوير](development.md)

</div>
