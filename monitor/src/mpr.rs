//! Файл проекта Monitor и EasyServer (`.mpr`): найти свойства объектов и
//! вписать им событие OnCanChange.
//!
//! Формат разобран по исходникам SCADA (`Project_main.pas`, `Units_main.pas`,
//! `PropertyList.pas`). Файл начинается с заголовка в 36 байт, в нём
//! положения разделов от начала файла:
//!
//! ```text
//!  0  "MPR" 07 D0 "10" .   — подпись
//!  8  Build                — версия формата (сейчас 49)
//! 12  UnitsPos             — объекты: число (4 байта), затем объекты подряд
//! 16  MapsPos              — кадры
//! 20  OptionsPos           — настройки проекта
//! 24  FileVersion          — растёт при каждом сохранении
//! 28  MonitorPos, 32 ServerPos
//! ```
//!
//! Объекты записаны значениями Delphi `TWriter`: у каждого значения байт типа
//! и длина, поэтому их можно пройти, не зная всех полей. Вписанный скрипт
//! удлиняет раздел объектов, и положения следующих разделов в заголовке
//! сдвигаются на ту же величину. После правки файл разбирается заново и
//! сверяется: раздел объектов должен кончаться ровно там, где начинается
//! следующий.

use std::ops::Range;

use anyhow::{Context, bail, ensure};

const HEADER_LEN: usize = 36;
const BUILD_AT: usize = 8;
const UNITS_AT: usize = 12;
const FILE_VERSION_AT: usize = 24;
/// Положения разделов после объектов: MapsPos, OptionsPos, MonitorPos, ServerPos.
const SECTION_POS_AT: [usize; 4] = [16, 20, 28, 32];
/// Формат, по которому написан разбор; старые файлы с другими полями не трогаем.
const MIN_BUILD: i32 = 46;

/// Свойство связано с тегом контроллера (`pmTag`).
pub const MODEL_TAG: i64 = 2;

// Типы значений Delphi TWriter (TValueType).
const VA_FALSE: u8 = 8;
const VA_TRUE: u8 = 9;
const VA_WSTRING: u8 = 18;

#[derive(Debug, Clone)]
pub struct Unit {
    pub name: String,
    /// Тип объекта (компонент): `HL`, `green_pdt`, …
    pub type_name: String,
    pub props: Vec<Prop>,
}

#[derive(Debug, Clone)]
pub struct Prop {
    pub name: String,
    pub caption: String,
    /// 0 — локальное, 1 — глобальное, 2 — тег, 3 — вычисляемое.
    pub model: i64,
    pub on_can_change: String,
    /// Где в файле лежит значение OnCanChange.
    span: Range<usize>,
}

impl Prop {
    pub fn is_tag(&self) -> bool {
        self.model == MODEL_TAG
    }
}

#[derive(Debug)]
pub struct Project {
    data: Vec<u8>,
    units: Vec<Unit>,
    units_end: usize,
}

/// Новый текст OnCanChange для свойства `props[prop]` объекта `units[unit]`.
pub struct Change {
    pub unit: usize,
    pub prop: usize,
    pub script: String,
}

impl Project {
    pub fn parse(data: Vec<u8>) -> anyhow::Result<Self> {
        ensure!(
            data.len() >= HEADER_LEN && &data[0..3] == b"MPR" && data[3..5] == [7, 0xD0],
            "это не файл проекта .mpr"
        );
        let build = read_i32(&data, BUILD_AT);
        ensure!(build >= MIN_BUILD, "версия формата проекта {build} слишком старая (нужна от {MIN_BUILD})");
        let units_pos = read_i32(&data, UNITS_AT);
        ensure!(units_pos > 0, "в проекте нет объектов");
        let mut r = Reader { data: &data, pos: units_pos as usize };
        let units = parse_units(&mut r).context("не удалось разобрать объекты проекта")?;
        let units_end = r.pos;
        // Следующий раздел должен начинаться ровно там, где кончились объекты:
        // иначе формат не тот, что мы знаем, и править файл нельзя.
        let next = SECTION_POS_AT
            .iter()
            .map(|&at| read_i32(&data, at))
            .filter(|&p| p > units_pos)
            .min()
            .map_or(data.len(), |p| p as usize);
        ensure!(
            units_end == next,
            "разбор объектов кончился на байте {units_end}, а следующий раздел начинается с {next}: \
             формат проекта (версия {build}) не совпадает с известным"
        );
        Ok(Self { data, units, units_end })
    }

    pub fn units(&self) -> &[Unit] {
        &self.units
    }

    pub fn file_version(&self) -> u32 {
        read_i32(&self.data, FILE_VERSION_AT) as u32
    }

    /// Файл с новыми OnCanChange. Счётчик сохранений растёт на 1, как при
    /// сохранении из редактора: Monitor и EasyServer сверяют его между собой.
    pub fn with_changes(&self, changes: &[Change]) -> anyhow::Result<Vec<u8>> {
        let mut spans: Vec<(Range<usize>, Vec<u8>)> = Vec::with_capacity(changes.len());
        for ch in changes {
            let prop = self.units.get(ch.unit).and_then(|u| u.props.get(ch.prop)).context("нет такого свойства")?;
            spans.push((prop.span.clone(), encode_wstring(&ch.script)));
        }
        spans.sort_by_key(|(span, _)| span.start);
        for pair in spans.windows(2) {
            ensure!(pair[0].0.end <= pair[1].0.start, "одно свойство изменено дважды");
        }

        let mut out = Vec::with_capacity(self.data.len() + spans.iter().map(|(_, b)| b.len()).sum::<usize>());
        let mut at = 0;
        for (span, bytes) in &spans {
            out.extend_from_slice(&self.data[at..span.start]);
            out.extend_from_slice(bytes);
            at = span.end;
        }
        out.extend_from_slice(&self.data[at..]);

        let delta = out.len() as i64 - self.data.len() as i64;
        for &pos_at in &SECTION_POS_AT {
            let pos = read_i32(&out, pos_at);
            if pos as usize >= self.units_end {
                let moved = i32::try_from(pos as i64 + delta).context("проект стал слишком большим")?;
                out[pos_at..pos_at + 4].copy_from_slice(&moved.to_le_bytes());
            }
        }
        let version = self.file_version().wrapping_add(1);
        out[FILE_VERSION_AT..FILE_VERSION_AT + 4].copy_from_slice(&version.to_le_bytes());

        // Проверка: новый файл разбирается и в нём ровно то, что вписали.
        let check = Project::parse(out.clone()).context("после правки проект не разбирается")?;
        for ch in changes {
            let got = &check.units[ch.unit].props[ch.prop].on_can_change;
            ensure!(*got == ch.script, "после правки OnCanChange прочитался не так, как записан");
        }
        Ok(out)
    }
}

fn parse_units(r: &mut Reader) -> anyhow::Result<Vec<Unit>> {
    let count = r.raw_i32()?;
    ensure!((0..100_000).contains(&count), "странное число объектов: {count}");
    let mut units = Vec::with_capacity(count as usize);
    for _ in 0..count {
        // Заголовок: имя, тип, «динамический», номер кадра.
        let name = r.string()?;
        let type_name = r.string()?;
        r.skip(2)?;
        let mut props = Vec::new();
        for _ in 0..r.count()? {
            let name = r.string()?;
            let caption = r.string()?;
            r.skip(2)?; // видимое, в отчёт
            let model = r.int()?;
            r.skip(2)?; // имя тега, OnChange
            let start = r.pos;
            let on_can_change = r.string()?;
            let span = start..r.pos;
            // Тип, «сохранять», значение по умолчанию и текущее, OnPropEval,
            // канал, приоритет, шесть строк связи с другим сервером.
            r.skip(13)?;
            skip_init_list(r)?;
            props.push(Prop { name, caption, model, on_can_change, span });
        }
        // Сообщения: 8 полей и список инициаторов у каждого.
        for _ in 0..r.count()? {
            r.skip(8)?;
            skip_init_list(r)?;
        }
        // Рецепты: 7 полей и список свойств по 4 поля.
        for _ in 0..r.count()? {
            r.skip(7)?;
            let n = r.count()?;
            r.skip(4 * n)?;
        }
        // Скрипты объекта: общие функции, после создания, перед удалением,
        // двойной щелчок; затем список дополнительных строк.
        r.skip(4)?;
        let n = r.count()?;
        r.skip(n)?;
        units.push(Unit { name, type_name, props });
    }
    Ok(units)
}

fn skip_init_list(r: &mut Reader) -> anyhow::Result<()> {
    let n = r.count()?;
    r.skip(2 * n)
}

fn read_i32(data: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

fn encode_wstring(s: &str) -> Vec<u8> {
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut out = Vec::with_capacity(5 + 2 * units.len());
    out.push(VA_WSTRING);
    out.extend_from_slice(&(units.len() as i32).to_le_bytes());
    for u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Одно значение TWriter.
enum Value {
    Int(i64),
    Bool,
    Str(String),
    Other,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> anyhow::Result<&[u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.data.len());
        let Some(end) = end else { bail!("файл оборвался на байте {}", self.pos) };
        let bytes = &self.data[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }

    fn raw_i32(&mut self) -> anyhow::Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn len32(&mut self) -> anyhow::Result<usize> {
        let n = self.raw_i32()?;
        usize::try_from(n).map_err(|_| anyhow::anyhow!("отрицательная длина {n} на байте {}", self.pos - 4))
    }

    fn value(&mut self) -> anyhow::Result<Value> {
        let at = self.pos;
        let t = self.take(1)?[0];
        Ok(match t {
            0 | 13 => Value::Other, // vaNull, vaNil
            2 => Value::Int(self.take(1)?[0] as i8 as i64),
            3 => Value::Int(i16::from_le_bytes(self.take(2)?.try_into().unwrap()) as i64),
            4 => Value::Int(i32::from_le_bytes(self.take(4)?.try_into().unwrap()) as i64),
            19 => Value::Int(i64::from_le_bytes(self.take(8)?.try_into().unwrap())),
            5 => self.take(10).map(|_| Value::Other)?,           // vaExtended
            15 => self.take(4).map(|_| Value::Other)?,           // vaSingle
            16 | 17 | 21 => self.take(8).map(|_| Value::Other)?, // vaCurrency, vaDate, vaDouble
            VA_FALSE | VA_TRUE => Value::Bool,
            6 | 7 => {
                // vaString, vaIdent: длина в одном байте, ANSI (cp1251).
                let n = self.take(1)?[0] as usize;
                Value::Str(cp1251(self.take(n)?))
            }
            12 => {
                let n = self.len32()?;
                Value::Str(cp1251(self.take(n)?))
            }
            20 => {
                let n = self.len32()?;
                Value::Str(String::from_utf8_lossy(self.take(n)?).into_owned())
            }
            VA_WSTRING => {
                let n = self.len32()?;
                let bytes = self.take(2 * n)?;
                let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                Value::Str(String::from_utf16_lossy(&units))
            }
            10 => {
                let n = self.len32()?;
                self.take(n).map(|_| Value::Other)?
            }
            _ => bail!("неизвестный тип значения {t} на байте {at}"),
        })
    }

    fn string(&mut self) -> anyhow::Result<String> {
        let at = self.pos;
        match self.value()? {
            Value::Str(s) => Ok(s),
            _ => bail!("на байте {at} ждали строку"),
        }
    }

    fn int(&mut self) -> anyhow::Result<i64> {
        let at = self.pos;
        match self.value()? {
            Value::Int(v) => Ok(v),
            _ => bail!("на байте {at} ждали число"),
        }
    }

    fn count(&mut self) -> anyhow::Result<usize> {
        let at = self.pos;
        let n = self.int()?;
        usize::try_from(n).ok().filter(|&n| n < 1_000_000).with_context(|| format!("странное число {n} на байте {at}"))
    }

    fn skip(&mut self, n: usize) -> anyhow::Result<()> {
        for _ in 0..n {
            self.value()?;
        }
        Ok(())
    }
}

/// Строки старых проектов — в кодировке Windows-1251.
fn cp1251(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0..=0x7F => b as char,
            0xC0..=0xFF => char::from_u32(0x410 + (b - 0xC0) as u32).unwrap(),
            0xA8 => 'Ё',
            0xB8 => 'ё',
            _ => '?',
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Запись значений как у Delphi TWriter — для тестовых проектов.
    #[derive(Default)]
    pub struct W(pub Vec<u8>);

    impl W {
        pub fn s(&mut self, s: &str) -> &mut Self {
            // Короткие строки — vaString, как в настоящих проектах.
            assert!(s.is_ascii() && s.len() < 256);
            self.0.push(6);
            self.0.push(s.len() as u8);
            self.0.extend_from_slice(s.as_bytes());
            self
        }
        pub fn ws(&mut self, s: &str) -> &mut Self {
            self.0.extend_from_slice(&encode_wstring(s));
            self
        }
        pub fn i(&mut self, v: i64) -> &mut Self {
            if let Ok(v) = i8::try_from(v) {
                self.0.push(2);
                self.0.push(v as u8);
            } else {
                self.0.push(4);
                self.0.extend_from_slice(&(v as i32).to_le_bytes());
            }
            self
        }
        pub fn b(&mut self, v: bool) -> &mut Self {
            self.0.push(if v { VA_TRUE } else { VA_FALSE });
            self
        }
    }

    /// Свойство в формате версии 49.
    fn prop(w: &mut W, name: &str, model: i64, on_can_change: &str) {
        w.s(name).ws(&format!("Свойство {name}")).b(true).b(false).i(model).s("").ws("x:=1;").ws(on_can_change);
        w.i(1).b(false).i(0).i(0).ws("").i(0x11a0000).i(5);
        for _ in 0..6 {
            w.s("");
        }
        w.i(1).s("A1").s("ST"); // список инициаторов из одной пары
    }

    /// Проект: два объекта, за ними «кадры» и «настройки» — просто байты.
    pub fn sample() -> Vec<u8> {
        let mut units = W::default();
        units.0.extend_from_slice(&2i32.to_le_bytes());
        for (name, props) in [("A5HL1", vec![("ST", 2), ("M", 2)]), ("SYSTEM", vec![("CMD", 1)])] {
            units.s(name).s("HL").b(false).i(1);
            units.i(props.len() as i64);
            for (p, model) in props {
                prop(&mut units, p, model, "");
            }
            units.i(1).s("MSG").ws("").b(true).b(false).ws("").ws("").i(0).i(0).i(0); // сообщение
            units.i(1).s("RC").s("").b(false).i(0).i(10).i(0).b(false).i(1).s("ST").s("A5HL1").i(1).i(7); // рецепт
            units.ws("").ws("").ws("").ws("if (1=1) end;").i(1).s("extra");
        }
        let units_pos = HEADER_LEN;
        let maps_pos = units_pos + units.0.len();
        let maps = b"MAPS-SECTION";
        let opts_pos = maps_pos + maps.len();
        let opts = b"OPTIONS";
        let mon_pos = opts_pos + opts.len();
        let mon = b"MONITOR";

        let mut data = Vec::new();
        data.extend_from_slice(b"MPR\x07\xD010\0");
        for v in [49, units_pos as i32, maps_pos as i32, opts_pos as i32, 185, mon_pos as i32, 0] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        data.extend_from_slice(&units.0);
        data.extend_from_slice(maps);
        data.extend_from_slice(opts);
        data.extend_from_slice(mon);
        data
    }

    #[test]
    fn parses_units_and_properties() {
        let p = Project::parse(sample()).unwrap();
        let names: Vec<_> = p.units().iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["A5HL1", "SYSTEM"]);
        let st = &p.units()[0].props[0];
        assert_eq!((st.name.as_str(), st.caption.as_str(), st.is_tag()), ("ST", "Свойство ST", true));
        assert!(!p.units()[1].props[0].is_tag());
        assert_eq!(p.file_version(), 185);
    }

    #[test]
    fn writes_script_and_moves_sections() {
        let original = sample();
        let p = Project::parse(original.clone()).unwrap();
        let script = "// подтверждение\r\nreturn(true);";
        let out = p.with_changes(&[Change { unit: 0, prop: 1, script: script.into() }]).unwrap();

        let q = Project::parse(out.clone()).unwrap();
        assert_eq!(q.units()[0].props[1].on_can_change, script);
        assert_eq!(q.units()[0].props[0].on_can_change, "");
        assert_eq!(q.file_version(), 186);
        // Разделы после объектов сдвинулись вместе с содержимым.
        let maps = read_i32(&out, 16) as usize;
        let opts = read_i32(&out, 20) as usize;
        let mon = read_i32(&out, 28) as usize;
        assert_eq!(&out[maps..maps + 12], b"MAPS-SECTION");
        assert_eq!(&out[opts..opts + 7], b"OPTIONS");
        assert_eq!(&out[mon..], b"MONITOR");
        assert_eq!(read_i32(&out, 32), 0, "нулевое положение не трогаем");

        // Обратно пустой скрипт — тот же файл, кроме счётчика сохранений.
        let back = q.with_changes(&[Change { unit: 0, prop: 1, script: String::new() }]).unwrap();
        assert_eq!(back.len(), original.len());
        assert_eq!(back[..24], original[..24]);
        assert_eq!(back[28..], original[28..]);
    }

    #[test]
    fn refuses_unknown_layout() {
        let mut data = sample();
        // Лишний байт в конце объектов — разбор не дойдёт ровно до кадров.
        let maps = read_i32(&data, 16) as usize;
        data.insert(maps, 0);
        for at in [16, 20, 28] {
            let v = read_i32(&data, at) + 1;
            data[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        let err = Project::parse(data).unwrap_err();
        assert!(format!("{err:#}").contains("не совпадает"), "{err:#}");

        let mut old = sample();
        old[8..12].copy_from_slice(&30i32.to_le_bytes());
        assert!(Project::parse(old).is_err());
        assert!(Project::parse(b"not a project at all, definitely not".to_vec()).is_err());
    }
}
