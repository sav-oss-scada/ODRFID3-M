#!/usr/bin/env python3
"""Собирает два PDF о доступе по пропуску.

docs/access-variants.pdf  — три понятия и три варианта схемы для сравнения.
docs/access-variant-2.pdf — выбранный вариант 2: одна схема на лист A4.
docs/access-scenarios.pdf — вариант 2: что уходит клиенту без считывателя, без карты и с картой.
docs/access-scenarios-full.pdf — те же три сценария полными схемами, по листу на каждый.

Нужны rsvg-convert (пакет librsvg) и шрифт Noto Sans.
Запуск из корня проекта: python3 scripts/make-access-pdf.py
"""

import subprocess
import tempfile
from pathlib import Path
from xml.sax.saxutils import escape

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "docs" / "access-variants.pdf"
OUT_V2 = ROOT / "docs" / "access-variant-2.pdf"
OUT_SC = ROOT / "docs" / "access-scenarios.pdf"
OUT_SCF = ROOT / "docs" / "access-scenarios-full.pdf"

W, H = 595.28, 841.89  # A4 в пунктах
M = 40  # поля страницы
FONT = "Noto Sans"
INK = "#2C2C2A"
MUTED = "#5F5E5A"
LINE = "#B4B2A9"

# Цвета блоков участников: заливка, рамка, заголовок, подпись.
GRAY = ("#F1EFE8", "#5F5E5A", "#2C2C2A", "#5F5E5A")
PURPLE = ("#EEEDFE", "#534AB7", "#26215C", "#534AB7")
TEAL = ("#E1F5EE", "#0F6E56", "#04342C", "#0F6E56")

# Понятия: название, вопрос, цвета полосы (заливка, рамка, текст).
TERMS = {
    "id": ("Идентификация", "кто ты?", ("#FAEEDA", "#EF9F27", "#633806")),
    "authn": ("Аутентификация", "правда ли это ты?", ("#E6F1FB", "#85B7EB", "#0C447C")),
    "authz": ("Авторизация", "что тебе можно?", ("#EAF3DE", "#97C459", "#27500A")),
}
NEUTRAL = ("#F5F4EF", "#D3D1C7", MUTED)

SVC = "сервис"
PANEL = "клиент"


def part(key, x, w, title, sub, colors, loop="right"):
    """Участник схемы. loop: с какой стороны линии рисовать действие «сам с собой»."""
    return dict(key=key, x=x, w=w, title=title, sub=sub, colors=colors, loop=loop)


# Шаги: ("term", понятие, где) | ("band", заголовок, где) | ("msg", от, кому, подпись)
#       | ("reply", от, кому, подпись) | ("self", кто, подпись)
# Подпись может быть строкой или списком строк.
VARIANTS = [
    dict(
        title="Вариант 1. Решает сервис",
        sub=["Как сейчас в учебном пульте. Сервис держит базу пропусков",
             "и проверяет каждую команду. Клиент только показывает."],
        parts=[
            part("R", 95, 116, "Считыватель", "ODRFID3-M", GRAY),
            part("S", 245, 150, "Сервис", "база, решает", PURPLE),
            part("P", 400, 130, "Клиент", "только показывает", TEAL, "left"),
            part("C", 522, 72, "ПЛК", "через шлюз", GRAY),
        ],
        steps=[
            ("term", "id", SVC),
            ("msg", "R", "S", "SCAN:+0001234562"),
            ("term", "authn", SVC),
            ("self", "S", "есть в базе"),
            ("term", "authz", SVC),
            ("msg", "S", "P", "открыт, уровень 2"),
            ("msg", "P", "S", "открыть V101"),
            ("self", "S", "уровень позволяет?"),
            ("msg", "S", "C", "открыть V101"),
            ("reply", "S", "P", "выполнено"),
            ("band", "Каждую секунду", SVC),
            ("msg", "S", "R", "AT+SCAN?"),
            ("reply", "R", "S", "на связи"),
            ("band", "Пропуск убрали", SVC),
            ("msg", "R", "S", "SCAN:-0001234562"),
            ("msg", "S", "P", "отсчёт 60 с"),
            ("self", "S", "60 с прошло"),
            ("msg", "S", "P", "доступ закрыт"),
        ],
    ),
    dict(
        title="Вариант 2. Сервис только передаёт",
        sub=["Сервис сообщает, есть ли считыватель и лежит ли пропуск,",
             "и передаёт его номер. Базу пропусков держит и решает клиент."],
        parts=[
            part("R", 95, 116, "Считыватель", "ODRFID3-M", GRAY),
            part("S", 245, 150, "Сервис", "только передаёт", PURPLE),
            part("P", 400, 130, "Клиент", "база, решает", TEAL, "left"),
            part("C", 522, 72, "ПЛК", "через шлюз", GRAY),
        ],
        steps=[
            ("term", "id", PANEL),
            ("msg", "R", "S", "SCAN:+0001234562"),
            ("msg", "S", "P", "карта 0001234562"),
            ("term", "authn", PANEL),
            ("self", "P", "есть в базе клиента"),
            ("term", "authz", PANEL),
            ("self", "P", "экран для уровня 2"),
            ("self", "P", "уровень позволяет?"),
            ("msg", "P", "C", "открыть V101"),
            ("reply", "C", "P", "выполнено"),
            ("band", "Каждую секунду", SVC),
            ("msg", "S", "R", "AT+SCAN?"),
            ("reply", "R", "S", "на связи"),
            ("msg", "S", "P", ["считыватель на связи,", "пропуск лежит"]),
            ("band", "Пропуск убрали", PANEL),
            ("msg", "R", "S", "SCAN:-0001234562"),
            ("msg", "S", "P", "пропуск убран"),
            ("self", "P", "отсчёт 60 с"),
            ("self", "P", "через 60 с закрыть"),
        ],
    ),
    dict(
        title="Вариант 3. Без сервиса",
        sub=["Считыватель подключён прямо к клиенту. Клиент сам держит",
             "COM-порт и базу пропусков и сам решает."],
        parts=[
            part("R", 110, 130, "Считыватель", "ODRFID3-M", GRAY),
            part("P", 330, 150, "Клиент", "COM-порт, база, решает", TEAL, "left"),
            part("C", 500, 90, "ПЛК", "через шлюз", GRAY),
        ],
        steps=[
            ("term", "id", PANEL),
            ("msg", "R", "P", "SCAN:+0001234562"),
            ("term", "authn", PANEL),
            ("self", "P", "есть в базе клиента"),
            ("term", "authz", PANEL),
            ("self", "P", "экран для уровня 2"),
            ("self", "P", "уровень позволяет?"),
            ("msg", "P", "C", "открыть V101"),
            ("reply", "C", "P", "выполнено"),
            ("band", "Каждую секунду", PANEL),
            ("msg", "P", "R", "AT+SCAN?"),
            ("reply", "R", "P", "на связи"),
            ("band", "Пропуск убрали", PANEL),
            ("msg", "R", "P", "SCAN:-0001234562"),
            ("self", "P", "отсчёт 60 с"),
            ("self", "P", "через 60 с закрыть"),
        ],
    ),
]

TERM_TEXT = {
    "id": ["Считыватель читает номер карты, например 0001234562. Это только заявка:",
           "сам номер ещё ничего не доказывает."],
    "authn": ["Номер есть в базе, и пропуск действует. С одной картой проверка слабая:",
              "карту можно скопировать. ПИН-код как второй фактор делает её надёжнее."],
    "authz": ["По уровню доступа решается, какие кнопки показать. Каждая команда",
              "проверяется ещё раз перед отправкой в ПЛК."],
}

# Строки таблицы: подпись, пояснение, понятие (для цвета), ячейки трёх вариантов.
TABLE = [
    ("Идентификация", "кто получает номер", "id",
     [["сервис"], ["клиент, через сервис"], ["клиент"]]),
    ("Аутентификация", "где база пропусков", "authn",
     [["сервис"], ["клиент"], ["клиент"]]),
    ("Авторизация", "проверка команд", "authz",
     [["сервис"], ["клиент"], ["клиент"]]),
    ("COM-порт", "кто его держит", None,
     [["сервис"], ["сервис"], ["клиент"]]),
    ("Команда в ПЛК", "откуда уходит", None,
     [["из сервиса"], ["из клиента"], ["из клиента"]]),
]


def text(x, y, s, size, color=INK, weight=400, anchor="start"):
    return (f'<text x="{x:.1f}" y="{y:.1f}" font-family="{FONT}" font-size="{size}" '
            f'font-weight="{weight}" fill="{color}" text-anchor="{anchor}">{escape(s)}</text>')


def rich(x, y, parts, size, color=INK):
    """Строка из кусков разной жирности: [(текст, вес), ...]."""
    spans = "".join(f'<tspan font-weight="{w}">{escape(s)}</tspan>' for s, w in parts)
    return f'<text xml:space="preserve" x="{x:.1f}" y="{y:.1f}" font-family="{FONT}" font-size="{size}" fill="{color}">{spans}</text>'


def rect(x, y, w, h, fill, stroke, rx=4, sw=0.6):
    return (f'<rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" rx="{rx}" '
            f'fill="{fill}" stroke="{stroke}" stroke-width="{sw}"/>')


def page(body):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="210mm" height="297mm" '
            f'viewBox="0 0 {W} {H}"><rect width="{W}" height="{H}" fill="#FFFFFF"/>'
            + "".join(body) + "</svg>")


def header(title, sub):
    out = [text(M, M + 22, title, 19, weight=600)]
    for n, line in enumerate(sub):
        out.append(text(M, M + 44 + n * 16, line, 11, MUTED))
    return out


def chevron(x, y, d):
    """Наконечник стрелки в точке x, смотрит вправо при d=1 и влево при d=-1."""
    return (f'<path d="M{x - 7 * d:.1f} {y - 4:.1f}L{x:.1f} {y:.1f}L{x - 7 * d:.1f} {y + 4:.1f}" '
            f'fill="none" stroke="{INK}" stroke-width="1.2" stroke-linejoin="round"/>')


def proc_bar(cx, top, bottom, colors):
    """Вертикальный прямоугольник «Обработка» на линии жизни участника."""
    fill, stroke, color = colors[0], colors[1], colors[2]
    mid = (top + bottom) / 2
    return (rect(cx - 10, top, 20, bottom - top, fill, stroke, rx=3, sw=0.8)
            + f'<text transform="translate({cx + 3.2:.1f} {mid:.1f}) rotate(-90)" font-family="{FONT}" '
              f'font-size="9" font-weight="600" fill="{color}" text-anchor="middle">Обработка</text>')


def diagram_page(v):
    parts = v["parts"]
    x = {p["key"]: p["x"] for p in parts}
    loop = {p["key"]: p["loop"] for p in parts}
    xs = sorted(x.values())
    out = header(v["title"], v["sub"]) if v["title"] else []

    box_top, box_h = v.get("box_top", 118), 54
    if v.get("scenario"):
        # Название сценария цветной полосой над участниками.
        name, (fill, stroke, color) = v["scenario"]
        out.append(rect(M - 6, M, W - 2 * M + 12, 24, fill, stroke))
        out.append(text(M + 6, M + 16, name, 11, color, 600))
        box_top = M + 38
    for p in parts:
        if p.get("absent"):
            out.append(f'<rect x="{p["x"] - p["w"] / 2:.1f}" y="{box_top}" width="{p["w"]}" '
                       f'height="{box_h}" rx="7" fill="#FFFFFF" stroke="{LINE}" stroke-width="0.8" '
                       f'stroke-dasharray="4 3"/>')
            out.append(text(p["x"], box_top + 23, p["title"], 12.5, LINE, 600, "middle"))
            out.append(text(p["x"], box_top + 40, "не подключён", 9.5, LINE, 400, "middle"))
            continue
        fill, stroke, c_title, c_sub = p["colors"]
        out.append(rect(p["x"] - p["w"] / 2, box_top, p["w"], box_h, fill, stroke, rx=7, sw=0.8))
        out.append(text(p["x"], box_top + 23, p["title"], 12.5, c_title, 600, "middle"))
        out.append(text(p["x"], box_top + 40, p["sub"], 9.5, c_sub, 400, "middle"))

    steps = v["steps"]
    lines_of = lambda s: s if isinstance(s, list) else [s]
    band_h, band_gap, pad = 24, 10, 7
    n_bands = sum(1 for s in steps if s[0] in ("term", "band", "note"))
    # Под полосой, за которой сразу идёт стрелка, оставляем зазор, чтобы подпись не касалась полосы.
    after_band = lambda n: (steps[n][0] in ("term", "band", "note") and n + 1 < len(steps)
                            and steps[n + 1][0] in ("msg", "reply", "self"))
    n_pad = sum(1 for n in range(len(steps)) if after_band(n))
    n_msgs = sum(1 for s in steps if s[0] in ("msg", "reply"))
    n_self = sum(1 for s in steps if s[0] == "self")
    n_proc = sum(1 for s in steps if s[0] == "proc")
    extra = sum(13 * (len(lines_of(s[3])) - 1) for s in steps if s[0] in ("msg", "reply"))
    top, bottom = box_top + box_h + 16, H - M - 18
    # «Обработка» — постоянной высоты, чтобы надпись всегда помещалась в прямоугольник.
    proc_h = 62
    fixed = n_bands * band_h + (n_bands - 1) * band_gap + n_pad * pad + extra + n_proc * proc_h
    row = min(46.0, (bottom - top - fixed) / (n_msgs + 1.15 * n_self))

    y = top
    gaps = []
    overlay = []  # прямоугольники «Обработка» рисуются поверх линий жизни
    colors = {p["key"]: p["colors"] for p in parts}
    last_in = None  # (кому пришла стрелка, её y) — чтобы «Обработка» начиналась от стрелки
    for n, s in enumerate(steps):
        kind = s[0]
        if kind == "proc":
            who = s[1]
            h = proc_h
            attached = last_in and last_in[0] == who
            bar_top = last_in[1] if attached else y + 2
            overlay.append(proc_bar(x[who], bar_top, y + h - (6 if attached else 2), colors[who]))
            y += h
            last_in = None
            continue
        last_in = None
        if kind == "note":
            if n:
                y += band_gap
            out.append(f'<rect x="{M - 6}" y="{y:.1f}" width="{W - 2 * M + 12:.1f}" height="{band_h}" '
                       f'rx="4" fill="#FFFFFF" stroke="{LINE}" stroke-width="0.8" stroke-dasharray="4 3"/>')
            out.append(text(W / 2, y + 16, s[1], 10.5, MUTED, 400, "middle"))
            gaps.append((y, y + band_h))
            y += band_h + (pad if after_band(n) else 0)
        elif kind in ("term", "band"):
            if n:
                y += band_gap
            if kind == "term":
                name, question, (fill, stroke, color) = TERMS[s[1]]
                label = [(name, 600), (f" — {question}", 400)]
            else:
                fill, stroke, color = NEUTRAL
                label = [(s[1], 600)]
            out.append(rect(M - 6, y, W - 2 * M + 12, band_h, fill, stroke))
            out.append(rich(M + 6, y + 16, label, 10.5, color))
            if s[2]:
                out.append(text(W - M - 4, y + 16, f"где: {s[2]}", 9.5, color, anchor="end"))
            gaps.append((y, y + band_h))
            y += band_h + (pad if after_band(n) else 0)
        elif kind in ("msg", "reply"):
            _, a, b, label = s
            lines = lines_of(label)
            y += 13 * (len(lines) - 1)
            ay = y + row * 0.68
            d = 1 if x[b] > x[a] else -1
            # Подпись ставим у получателя: между ним и соседней линией со стороны отправителя.
            i = xs.index(x[b])
            near = xs[i - d]
            cx = (near + x[b]) / 2
            for k, line in enumerate(reversed(lines)):
                out.append(text(cx, ay - 7 - 13 * k, line, 10.5, INK, 400, "middle"))
            nxt = steps[n + 1] if n + 1 < len(steps) else None
            tip = x[b] - (11 if nxt and nxt[0] == "proc" and nxt[1] == b else 3) * d
            dash = ' stroke-dasharray="5 3"' if kind == "reply" else ""
            out.append(f'<line x1="{x[a]:.1f}" y1="{ay:.1f}" x2="{tip:.1f}" y2="{ay:.1f}" '
                       f'stroke="{INK}" stroke-width="1"{dash}/>')
            out.append(chevron(tip, ay, d))
            last_in = (b, ay)
            y += row
        else:
            _, who, label = s
            h = row * 1.15
            lx, y1 = x[who], y + h * 0.35
            y2 = y1 + 16
            d = 1 if loop[who] == "right" else -1
            out.append(f'<path d="M{lx:.1f} {y1:.1f}H{lx + 26 * d:.1f}V{y2:.1f}H{lx + 3 * d:.1f}" '
                       f'fill="none" stroke="{INK}" stroke-width="1"/>')
            out.append(chevron(lx + 3 * d, y2, -d))
            anchor = "start" if d == 1 else "end"
            out.append(text(lx + 34 * d, (y1 + y2) / 2 + 4, label, 10.5, INK, 400, anchor))
            y += h

    end = y + 10
    for p in parts:
        if p.get("absent"):
            continue
        start = box_top + box_h
        for g0, g1 in gaps + [(end, end)]:
            out.append(f'<line x1="{p["x"]}" y1="{start:.1f}" x2="{p["x"]}" y2="{g0:.1f}" '
                       f'stroke="{LINE}" stroke-width="0.8" stroke-dasharray="3 3"/>')
            start = g1
    out += overlay

    out.append(text(M, H - M, v.get("footer", "Клиент — программа на панельном ПК."), 9, MUTED))
    out.append(text(W - M, H - M, "Пунктир: ответ на запрос.", 9, MUTED, anchor="end"))
    return page(out)


def terms_page():
    out = header("Доступ по пропуску: три варианта",
                 ["Шаги одни и те же. Разница в том, какая программа их выполняет."])
    y = 130
    out.append(text(M, y, "Три понятия", 14, INK, 600))
    y += 28
    for key in ("id", "authn", "authz"):
        name, question, (fill, stroke, color) = TERMS[key]
        out.append(rect(M, y - 10, 11, 11, fill, stroke, rx=2, sw=0.8))
        out.append(rich(M + 19, y, [(name, 600), (f" — {question}", 400)], 12.5, color))
        y += 18
        for line in TERM_TEXT[key]:
            out.append(text(M + 19, y, line, 11))
            y += 16
        y += 14

    y += 14
    out.append(text(M, y, "Кто что делает", 14, INK, 600))
    y += 14
    cols = [M, M + 130, M + 258, M + 386]
    widths = [130, 128, 128, W - 2 * M - 386]
    out.append(rect(M, y, W - 2 * M, 26, "#F5F4EF", "#D3D1C7", rx=0))
    for n, title in enumerate(["Вариант 1", "Вариант 2", "Вариант 3"], start=1):
        out.append(text(cols[n] + 8, y + 17, title, 10.5, INK, 600))
    y += 26
    row_h = 40
    for label, hint, term, cells in TABLE:
        if term:
            fill, stroke, color = TERMS[term][2]
            out.append(rect(cols[0] + 8, y + 8, 9, 9, fill, stroke, rx=2, sw=0.8))
            lx = cols[0] + 22
        else:
            color, lx = INK, cols[0] + 8
        out.append(text(lx, y + 17, label, 10.5, color, 600))
        out.append(text(lx, y + 31, hint, 9.5, MUTED))
        for n, cell in enumerate(cells, start=1):
            for k, line in enumerate(cell):
                out.append(text(cols[n] + 8, y + 17 + 14 * k, line, 10.5))
        y += row_h
        out.append(f'<line x1="{M}" y1="{y:.1f}" x2="{W - M}" y2="{y:.1f}" stroke="#D3D1C7" stroke-width="0.6"/>')
    for n in (1, 2, 3):
        out.append(f'<line x1="{cols[n]}" y1="{y - row_h * len(TABLE) - 26:.1f}" x2="{cols[n]}" '
                   f'y2="{y:.1f}" stroke="#D3D1C7" stroke-width="0.6"/>')
    out.append(text(M, y + 20, "Клиент — программа на панельном ПК (HMI).", 9.5, MUTED))
    out.append(text(M, H - M, "Дальше по одной странице на каждый вариант.", 9, MUTED))
    return page(out)


# --- Вариант 2: сервис передаёт состояние, решает клиент. Один лист. ---

V2 = dict(
    title="",
    sub=[],
    box_top=M,
    footer="Клиент спрашивает раз в секунду и сразу после запуска получает состояние.",
    parts=[
        part("R", 112, 150, "Считыватель", "ODRFID3-M", GRAY),
        part("S", 297.6, 168, "Сервис", "опрос раз в секунду", PURPLE),
        part("P", 483, 150, "Клиент", "база, решает", TEAL, "left"),
    ],
    steps=[
        ("band", "Всегда, с включения ПК, раз в секунду", SVC),
        ("msg", "S", "R", "какая карта? (AT+I)"),
        ("reply", "R", "S", "+UID=… или пусто"),
        ("msg", "P", "S", "какое состояние?"),
        ("reply", "S", "P", ["считыватель 1/0, пропуск 1/0,", "номер"]),
        ("term", "id", PANEL),
        ("msg", "S", "R", "какая карта?"),
        ("reply", "R", "S", "+UID=…, карта есть"),
        ("msg", "P", "S", "какое состояние?"),
        ("reply", "S", "P", ["считыватель=1, пропуск=1,", "номер 0001234562"]),
        ("term", "authn", PANEL),
        ("proc", "P"),
        ("term", "authz", PANEL),
        ("proc", "P"),
        ("band", "Пропуск убрали", PANEL),
        ("msg", "S", "R", "какая карта?"),
        ("reply", "R", "S", "пусто"),
        ("msg", "P", "S", "какое состояние?"),
        ("reply", "S", "P", "считыватель=1, пропуск=0"),
        ("proc", "P"),
    ],
)


# --- Вариант 2: мини-схемы по состояниям считывателя и карты. Один лист. ---

SC_X = {"R": 112, "S": 297.6, "P": 483}
SC_BOX = [("R", 150, "Считыватель", GRAY), ("S", 168, "Сервис", PURPLE),
          ("P", 150, "Клиент", TEAL)]
SC_LOOP = {"S": 1, "P": -1}

SCENARIOS = [
    dict(title="1. Считывателя нет", colors=("#FAECE7", "#F0997B", "#712B13"), reader=False,
         steps=[
             ("self", "S", "считыватель не найден"),
             ("msg", "P", "S", "какое состояние?"),
             ("reply", "S", "P", ["считыватель=0, пропуск=0,", "номер = пусто"]),
             ("proc", "P"),
         ]),
    dict(title="2. Считыватель есть, карты нет", colors=("#FAEEDA", "#EF9F27", "#633806"), reader=True,
         steps=[
             ("msg", "S", "R", "какая карта? (AT+I)"),
             ("reply", "R", "S", "пусто"),
             ("msg", "P", "S", "какое состояние?"),
             ("reply", "S", "P", ["считыватель=1, пропуск=0,", "номер = пусто"]),
             ("proc", "P"),
         ]),
    dict(title="3. Считыватель есть, карта есть", colors=("#EAF3DE", "#97C459", "#27500A"), reader=True,
         steps=[
             ("msg", "S", "R", "какая карта? (AT+I)"),
             ("reply", "R", "S", "+UID=…"),
             ("msg", "P", "S", "какое состояние?"),
             ("reply", "S", "P", ["считыватель=1, пропуск=1,", "номер = 0001234562"]),
             ("proc", "P"),
         ]),
]


def scenarios_page():
    band_h, box_h, gap, proc_h = 24, 30, 14, 58
    lines_of = lambda v: v if isinstance(v, list) else [v]
    fixed, units = 0.0, 0.0
    for sc in SCENARIOS:
        fixed += band_h + 10 + box_h + 4 + 10
        for st in sc["steps"]:
            if st[0] == "self":
                units += 1.4
            elif st[0] == "proc":
                fixed += proc_h
            else:
                units += 1
                fixed += 13 * (len(lines_of(st[3])) - 1)
    fixed += gap * (len(SCENARIOS) - 1)
    top, bottom = M, H - M - 22
    row = min(44.0, (bottom - top - fixed) / units)

    out, y = [], top
    for n, sc in enumerate(SCENARIOS):
        if n:
            y += gap
        fill, stroke, color = sc["colors"]
        out.append(rect(M - 6, y, W - 2 * M + 12, band_h, fill, stroke))
        out.append(text(M + 6, y + 16, sc["title"], 11, color, 600))
        y += band_h + 10

        for key, w, title, (bf, bs, bt, _) in SC_BOX:
            x = SC_X[key]
            if key == "R" and not sc["reader"]:
                out.append(f'<rect x="{x - w / 2:.1f}" y="{y:.1f}" width="{w}" height="{box_h}" rx="6" '
                           f'fill="#FFFFFF" stroke="{LINE}" stroke-width="0.8" stroke-dasharray="4 3"/>')
                out.append(text(x, y + 19, "не подключён", 11, LINE, 600, "middle"))
            else:
                out.append(rect(x - w / 2, y, w, box_h, bf, bs, rx=6, sw=0.8))
                out.append(text(x, y + 19, title, 11, bt, 600, "middle"))
        y += box_h
        life_top = y
        y += 4

        overlay, last_in = [], None
        for si, st in enumerate(sc["steps"]):
            if st[0] == "proc":
                who = st[1]
                h = proc_h
                bar_top = last_in[1] if last_in and last_in[0] == who else y + 6
                overlay.append(proc_bar(SC_X[who], bar_top, y + h - 8,
                                        next(c for k, _, _, c in SC_BOX if k == who)))
                y += h
                last_in = None
                continue
            last_in = None
            if st[0] == "self":
                _, who, label = st
                h = row * 1.4
                lx, d = SC_X[who], SC_LOOP[who]
                y1 = y + h * 0.3
                y2 = y1 + 14
                out.append(f'<path d="M{lx:.1f} {y1:.1f}H{lx + 24 * d:.1f}V{y2:.1f}H{lx + 3 * d:.1f}" '
                           f'fill="none" stroke="{INK}" stroke-width="1"/>')
                out.append(chevron(lx + 3 * d, y2, -d))
                out.append(text(lx + 32 * d, (y1 + y2) / 2 + 4, label, 10.5, INK, 400,
                                "start" if d == 1 else "end"))
                y += h
            else:
                kind, a, b, label = st
                lines = lines_of(label)
                y += 13 * (len(lines) - 1)
                ay = y + row * 0.68
                d = 1 if SC_X[b] > SC_X[a] else -1
                cx = (SC_X[a] + SC_X[b]) / 2
                for k, line in enumerate(reversed(lines)):
                    out.append(text(cx, ay - 7 - 13 * k, line, 10.5, INK, 400, "middle"))
                nxt = sc["steps"][si + 1] if si + 1 < len(sc["steps"]) else None
                tip = SC_X[b] - (11 if nxt and nxt[0] == "proc" and nxt[1] == b else 3) * d
                dash = ' stroke-dasharray="5 3"' if kind == "reply" else ""
                out.append(f'<line x1="{SC_X[a]:.1f}" y1="{ay:.1f}" x2="{tip:.1f}" y2="{ay:.1f}" '
                           f'stroke="{INK}" stroke-width="1"{dash}/>')
                out.append(chevron(tip, ay, d))
                last_in = (b, ay)
                y += row
        y += 10
        for key, *_ in SC_BOX:
            if key == "R" and not sc["reader"]:
                continue
            out.append(f'<line x1="{SC_X[key]}" y1="{life_top:.1f}" x2="{SC_X[key]}" y2="{y:.1f}" '
                       f'stroke="{LINE}" stroke-width="0.8" stroke-dasharray="3 3"/>')
        out += overlay

    out.append(text(M, H - M, "В каждом сценарии клиент спрашивает состояние раз в секунду.", 9, MUTED))
    out.append(text(W - M, H - M, "Пунктир: ответ на запрос.", 9, MUTED, anchor="end"))
    return page(out)


# --- Вариант 2: полная схема каждого сценария на своём листе. ---

def sc_parts(reader=True):
    r = part("R", 112, 150, "Считыватель", "ODRFID3-M", GRAY)
    if not reader:
        r = dict(r, absent=True)
    return [r,
            part("S", 297.6, 168, "Сервис", "опрос раз в секунду", PURPLE),
            part("P", 483, 150, "Клиент", "база, решает", TEAL, "left")]


SC_FOOTER = "Сервис только отвечает на запрос, решает клиент."
STATE_00 = ["считыватель=0, пропуск=0,", "номер = пусто"]
STATE_10 = ["считыватель=1, пропуск=0,", "номер = пусто"]
STATE_11 = ["считыватель=1, пропуск=1,", "номер = 0001234562"]

SC_FULL = [
    dict(
        title="", sub=[], footer=SC_FOOTER, parts=sc_parts(reader=False),
        scenario=("Сценарий 1. Считывателя нет", SCENARIOS[0]["colors"]),
        steps=[
            ("band", "Всегда, с включения ПК, раз в секунду", SVC),
            ("self", "S", "считыватель не найден"),
            ("msg", "P", "S", "какое состояние?"),
            ("reply", "S", "P", STATE_00),
            ("proc", "P"),
            ("band", "Если считыватель выдернули во время работы", PANEL),
            ("self", "S", "нет ответа за 1 с"),
            ("msg", "P", "S", "какое состояние?"),
            ("reply", "S", "P", STATE_00),
            ("proc", "P"),
            ("band", "Считыватель подключили", SVC),
            ("self", "S", "найден, S/N совпал"),
            ("msg", "P", "S", "какое состояние?"),
            ("reply", "S", "P", STATE_10),
            ("proc", "P"),
            ("note", "Дальше сценарий 2 или 3."),
        ],
    ),
    dict(
        title="", sub=[], footer=SC_FOOTER, parts=sc_parts(),
        scenario=("Сценарий 2. Считыватель есть, карты нет", SCENARIOS[1]["colors"]),
        steps=[
            ("band", "Включили ПК", SVC),
            ("msg", "S", "R", "ATI"),
            ("reply", "R", "S", "S/N 1A2B3C4D5E6F, OK"),
            ("msg", "S", "R", "AT+H0 (без клавиатуры)"),
            ("band", "Всегда, раз в секунду", SVC),
            ("msg", "S", "R", "какая карта? (AT+I)"),
            ("reply", "R", "S", "пусто (OK)"),
            ("msg", "P", "S", "какое состояние?"),
            ("reply", "S", "P", STATE_10),
            ("proc", "P"),
            ("band", "Если пропуск убрали во время работы", PANEL),
            ("msg", "S", "R", "какая карта?"),
            ("reply", "R", "S", "пусто"),
            ("msg", "P", "S", "какое состояние?"),
            ("reply", "S", "P", STATE_10),
            ("proc", "P"),
        ],
    ),
    dict(
        title="", sub=[], footer=SC_FOOTER, parts=sc_parts(),
        scenario=("Сценарий 3. Считыватель есть, карта есть", SCENARIOS[2]["colors"]),
        steps=[
            ("band", "Всегда, раз в секунду", SVC),
            ("msg", "S", "R", "какая карта? (AT+I)"),
            ("reply", "R", "S", "+UID=…, карта есть"),
            ("msg", "P", "S", "какое состояние?"),
            ("reply", "S", "P", STATE_11),
            ("term", "id", PANEL),
            ("proc", "P"),
            ("term", "authn", PANEL),
            ("proc", "P"),
            ("term", "authz", PANEL),
            ("proc", "P"),
            ("band", "Каждую секунду, пока пропуск лежит", SVC),
            ("msg", "S", "R", "какая карта?"),
            ("reply", "R", "S", "та же"),
            ("msg", "P", "S", "какое состояние?"),
            ("reply", "S", "P", "то же состояние"),
        ],
    ),
]


def build(path, pages):
    with tempfile.TemporaryDirectory() as tmp:
        files = []
        for n, svg in enumerate(pages, start=1):
            f = Path(tmp) / f"{n}.svg"
            f.write_text(svg, encoding="utf-8")
            files.append(str(f))
        subprocess.run(["rsvg-convert", "-f", "pdf", "-o", str(path), *files], check=True)
    print(path)


def main():
    build(OUT, [terms_page()] + [diagram_page(v) for v in VARIANTS])
    build(OUT_V2, [diagram_page(V2)])
    build(OUT_SC, [scenarios_page()])
    build(OUT_SCF, [diagram_page(v) for v in SC_FULL])


if __name__ == "__main__":
    main()
