<div dir="rtl">

# التثبيت

تشرح هذه الصفحة كيف تبني Hermes، وتبدأ أول محادثة، وتفصل إعداداته عن إعدادات نسخة Python من Hermes.

## التثبيت بأمر واحد

لا يحتاج برنامج التثبيت إلى صلاحيات المسؤول. يضيف الأمر `hermes-rs` للمستخدم الحالي ويحفظ الإعدادات في `~/.hermes-rs`.

</div>

**Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.ps1 | iex
```

<div dir="rtl">

افتح طرفية جديدة. ثم اربط نموذجًا وشغّل الوكيل:

</div>

```bash
hermes-rs setup
hermes-rs
```

<div dir="rtl">

تحتاج إلى القسمين التاليين فقط إذا كنت تبني البرنامج من الشيفرة المصدرية.

## البناء والتشغيل

تحتاج إلى Git وRust وCargo. نفّذ هذه الأوامر في المجلد الجذر للمستودع:

</div>

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

<div dir="rtl">

يطلب الأمر `setup` نموذجًا ومفتاحًا. ويُخفي المفتاح أثناء كتابته.

في المحادثة، اختر نموذجًا وأعطِ الوكيل مهمة:

</div>

```text
/model
اعثر على نقطة الدخول إلى CLI واشرح كيف يصل الطلب إلى النموذج.
```

<div dir="rtl">

لتنفيذ مهمة واحدة من سكربت، استخدم `chat -q`:

</div>

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

<div dir="rtl">

## إنشاء الأمر hermes-rs

تستخدم الصفحات الأخرى الاسم القصير `hermes-rs`. أضف &lrm;`~/.local/bin` إلى المتغير `PATH`، ثم أنشئ الرابط مرة واحدة:

</div>

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

<div dir="rtl">

يشغّل السكربت الأحدث من نسختي البناء: `target/debug/hermes` أو `target/release/hermes`. بعد أن تغيّر الشيفرة المصدرية، ابنِ البرنامج من جديد. أما الأمر `HERMES_USE_CARGO=1 hermes-rs` فيشغّل البرنامج دائمًا عبر Cargo.

## الاستخدام إلى جانب نسخة Python

لا يتشارك البرنامجان الإعدادات:

| البرنامج | مجلد الإعدادات |
|---|---|
| نسخة Python، الأمر `hermes` | &lrm;`~/.hermes` |
| `hermes-rs` | &lrm;`~/.hermes-rs` |

لكل مجلد ملف `config.yaml` وملف &lrm;`.env` خاصان به. يحدد المتغير `HERMES_HOME` مجلدًا آخر. في هذا الدليل، يعني &lrm;`<home>`&lrm; المجلد المستخدم حاليًا.

إذا شغّلت الملف التنفيذي مباشرةً دون السكربت، فإنه يستخدم &lrm;`~/.hermes`. عيّن المتغير `HERMES_HOME` لتبقى الإعدادات منفصلة.

## استخدام ملفات التعريف

ملف التعريف مجموعة إعدادات منفصلة في &lrm;`<home>/profiles/<name>`&lrm;. اختره بالخيار &lrm;`-p`:

</div>

```bash
hermes-rs -p work
```

<div dir="rtl">

يعرف سكربت التشغيل أيضًا اسمين للروابط. يختار هذان الاسمان ملفي التعريف `master-codex` و`master-opencode`:

</div>

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

<div dir="rtl">

إذا نسخت ملف تعريف من نسخة Python، فتحقق من تسجيل الدخول والخطافات وقواعد الموافقة. يمكن لملف تعريف OpenCode Console أن يستخدم واجهة Responses API والإعداد `key_cmd`، وهو أمر يطبع رمز الوصول. عندئذٍ تسري قواعد مساحة العمل في Console على كل استدعاء أداة، ويمكنها أن تمنعه.

## بناء نسخة الإصدار

</div>

```bash
cargo build --release -p hermes-cli
```

<div dir="rtl">

الملف الناتج هو `target/release/hermes`. يمكنك نسخه إلى حاسوب آخر له النظام نفسه ونوع المعالج نفسه.

## التشغيل في Docker

يبني الملف `Dockerfile` في هذا المستودع البرنامج، ويحفظ كل البيانات في &lrm;`/data`. اربط وحدة تخزين دائمة بهذا المسار. تعمل الحاوية بالمستخدم `hermes`، وليس بالمستخدم root.

## تثبيت نسخة Lumio Research

يعتمد هذا المشروع على النسخة التي نقلتها Lumio Research إلى Rust. نسخها الجاهزة أقدم من هذا المستودع أو لها ميزات مختلفة.

يتعرّف برنامج التثبيت على نظامك ومعالجك:

</div>

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

<div dir="rtl">

يستطيع Cargo بناء المشروع نفسه من Git:

</div>

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

<div dir="rtl">

توجد أيضًا [ملفات جاهزة](https://github.com/Lumio-Research/hermes-agent-rs/releases) وصورة Docker باسم `ghcr.io/lumio-research/hermes-agent-rs`. تحفظ هذه الصورة بياناتها في &lrm;`/root/.hermes`.

---

[المحتويات](README.md) · التالي: [النماذج وتسجيل الدخول](models.md)

</div>
