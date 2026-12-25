//! Writes Simplified Chinese as it is written in Taiwan, offline.
//!
//! `Script::of` looks at everything that is known about one album, because a single title is often
//! not enough: 国 and 会 are also ordinary Japanese characters. Only text of an album that is really
//! in Simplified Chinese is converted; Japanese, Korean and Latin text is left alone.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::han_fold::{fold_han, fold_table};

/// The usual character where the table for comparing knows several, or none.
const USUAL: &str = "专專严嚴个個丰豐乐樂从從仑崙儿兒关關兹茲兽獸冲衝净淨凄淒别別剑劍劝勸劳勞单單卖賣卤滷历歷压壓县縣发發变變叹嘆听聽启啟\
    哗嘩啮嚙团團图圖圆圓坏壞坛壇埙塤墙牆壳殼处處复復奖獎妆妝实實对對尝嘗尽盡并並广廣应應弥彌弹彈强強归歸当當怀懷总總恶惡戏戲\
    战戰扩擴扬揚择擇捣搗掸撣摄攝摆擺摇搖斋齋晓曉术術杂雜权權构構枪槍栀梔栈棧棂欞樱櫻橹櫓檩檁欢歡殒殞毁毀气氣汇匯泪淚泷瀧泻瀉\
    泽澤济濟涩澀湿濕满滿滨濱濑瀨灵靈炼煉烟煙烧燒猎獵猕獼痈癰瘪癟盐鹽监監盘盤积積签簽纤纖线線经經绘繪绦絛继繼续續绿綠缘緣缚縛\
    罗羅胧朧脏髒艳豔艺藝苏蘇荡蕩荣榮药藥获獲萤螢衔銜袅裊观觀览覽觉覺让讓证證译譯读讀谣謠赖賴赞讚转轉轻輕边邊迟遲迹跡递遞钱錢\
    钺鉞钻鑽钽鉭铁鐵铣銑铲鏟铸鑄链鏈锈鏽镶鑲闲閒阳陽陕陝险險隐隱须須颜顏饥飢饼餅馈饋馍饃驿驛验驗骚騷骞騫鳌鰲鸡雞鹇鷴齐齊龄齡\
    龙龍么麼里裡于於云雲丑醜仆僕佣傭准準几幾后後咸鹹夸誇帘簾愿願扑撲挂掛晒曬杰傑檐簷涌湧筑築荐薦虫蟲刮刮钟鐘\
    着著没沒温溫内內录錄吴吳吕呂黄黃恒恆为為悦悅户戶产產众眾说說脱脫税稅锐銳蕴蘊减減况況决決凑湊凉涼争爭静靜奥奧册冊游遊绛絳啰囉\
    强強卫衛岁歲冰冰伪偽鹅鵝裏裡爲為麽麼衆眾群群";

/// Words in which a character is not written the usual way, or in which one that usually stays
/// changes. The simplified spelling follows from them.
const WORDS: &str = "\
    游泳 上游 下游 中游 游魚 魚游 游水 洄游 游過 游向 游來游去 力爭上游 \
    棕髮 自然捲 三十而慄 戰慄 顫慄 慄然 一齣戲 一齣 富嶽 山嶽 五嶽 鑑賞 年鑑 鑑定 借鑑 印鑑 鳳凰于飛 智鬥 鬥虎 鬥曲 麻里 西里 \
    烏蘇里 憑藉 藉口 著作 原著 名著 北侖 張震嶽 郭金發 不要採 沉澱 積澱 黃霑 丁噹 周杰倫 \
    頭髮 秀髮 長髮 短髮 白髮 黑髮 金髮 銀髮 髮絲 髮型 髮夾 髮香 髮梢 理髮 毛髮 捲髮 染髮 剪髮 結髮 髮妻 髮簪 散髮 華髮 亂髮 一頭髮 鬢髮 髮際 怒髮衝冠 披髮 髮如雪 髮辮 落髮 削髮 洗髮 脫髮 直髮 千鈞一髮 髮色 \
    皇后 王后 太后 天后 影后 歌后 后妃 后羿 后土 母后 后冠 豔后 妖后 后宮 帝后 封后 武后 呂后 蜂后 后里 舞后 視后 賽后 后座力 埃及豔后 后稷 后母 \
    公里 英里 千里 萬里 里程 鄰里 鄉里 故里 百里 十里 九里 八里 七里 六里 五里 四里 三里 二里 幾里 里長 里民 里仁 里巷 華里 海里 \
    里昂 里斯 里約 里奧 里歐 里爾 里克 里奇 里德 里弗 里維 里拉 里根 里希 里茲 里姆 里薩 里尼 里加 里諾 里亞 里卡 里安 里士 里程碑 里斯本 \
    阿里 巴里 瑪里 米里 加里 梅里 哈里 拉里 托里 塞里 薩里 索里 洛里 凱里 特里 莫里 德里 克里 切里 雷里 維里 歐里 貝里 羅里 亨里 吉里 波里 菲里 布里 蒂里 迪里 比里 普里 蓋里 尼里 奧里 亞里 埃里 弗里 恩里 納里 卡里 馬里 杰里 傑里 達里 古里 \
    哪裡 那裡 這裡 心裡 夢裡 夜裡 眼裡 風裡 雨裡 懷裡 手裡 家裡 城裡 山裡 水裡 海裡 歌裡 \
    一隻鳥 一隻貓 一隻狗 一隻小 一隻大 一隻羊 一隻狼 一隻船 一隻蝴 一隻蝶 一隻手 一隻眼 一隻耳 一隻鞋 一隻蜜 一隻老 一隻青 一隻白 一隻黑 一隻孤 一隻雁 一隻螞 一隻燕 一隻風 一隻飛 一隻鴿 一隻兔 一隻雞 一隻鴨 一隻豬 一隻熊 一隻野 一隻迷 一隻羔 一隻腳 \
    兩隻 三隻 四隻 五隻 六隻 七隻 八隻 九隻 十隻 百隻 千隻 萬隻 幾隻 隻身 隻影 隻字 船隻 形單影隻 隻眼 \
    颱風 輪迴 迴旋 巡迴 迴響 迴廊 迴盪 縈迴 迂迴 迴避 迴路 迴轉 迴圈 低迴 \
    乾杯 乾淨 乾燥 餅乾 曬乾 風乾 乾枯 乾涸 吹乾 擦乾 哭乾 流乾 喝乾 乾了 乾脆 乾柴 乾糧 乾旱 乾坤 乾隆 未乾 不乾 乾巴 乾渴 乾草 陰乾 豆腐乾 淚乾 乾媽 乾爹 乾燥花 口乾 烘乾 \
    幹活 幹什麼 幹嘛 能幹 骨幹 樹幹 幹部 幹掉 才幹 主幹 軀幹 枝幹 幹勁 苦幹 幹線 \
    合併 吞併 併發 兼併 併吞 \
    關係 聯繫 維繫 心繫 繫著 繫上 情繫 繫鈴 \
    席捲 捲入 龍捲風 捲起 風捲 捲土重來 捲心菜 花捲 春捲 捲曲 捲走 漫捲 捲簾 \
    戰鬥 奮鬥 鬥爭 決鬥 搏鬥 格鬥 鬥牛 鬥志 爭鬥 打鬥 鬥魚 鬥嘴 鬥士 鬥氣 械鬥 纏鬥 鬥地主 鬥雞 鬥陣 鬥一鬥 鬥法 \
    灕江 不捨 取捨 捨得 捨不得 捨棄 割捨 施捨 難捨 捨身 捨我 捨去 捨命 難分難捨 \
    濛濛 迷濛 空濛 細雨濛 灰濛 霧濛 \
    採訪 採茶 採花 採摘 採集 採購 採用 採蓮 採桑 採紅菱 採蘑菇 採樣 開採 採檳榔 採風 採取 採菊 採藥 採薇 採擷 採一 \
    麵包 麵條 拉麵 麵粉 炸醬麵 牛肉麵 泡麵 方便麵 麵線 麵館 湯麵 吃麵 涼麵 \
    于歸 人云亦云 云云 詩云 子云 \
    多餘 其餘 剩餘 餘生 餘地 餘韻 餘音 餘暉 餘溫 殘餘 業餘 餘波 餘情 餘年 有餘 餘下 餘味 餘燼 餘香 餘光 之餘 餘額 \
    小丑 丑角 丑時 辛丑 癸丑 乙丑 丁丑 己丑 丑旦 前仆後繼 佣金 夥伴 大夥 一夥 同夥 夥計 彷彿 \
    准許 批准 不准 准予 獲准 准考 恩准 核准 照准 只准 准將 茶几 窗明几淨 \
    規劃 策劃 劃分 企劃 刻劃 劃破 劃過 計劃 劃時代 劃一 劃下 劃開 颳風 颳起 \
    製作 製造 複製 監製 錄製 煉製 特製 繪製 自製 研製 製片 製品 製成 印製 精製 重製 製譜 製樂 後製 調製 \
    複雜 重複 複數 複合 繁複 複習 複述 複製品 複刻 複印 \
    鞦韆 蘿蔔 佔領 佔據 佔有 獨佔 霸佔 強佔 佔用 呼籲 \
    週末 週年 一週 週刊 上週 下週 本週 每週 週日 週六 週五 週期 兩週 週報 週三 週二 週四 三週 週歲 \
    咸豐 咸陽 咸寧 咸宜 夸父 生薑 薑湯 薑黃 老薑 薑餅 \
    特徵 象徵 徵兆 徵求 徵集 徵婚 徵文 徵召 徵信 徵收 防禦 抵禦 \
    雜誌 日誌 標誌 墓誌 誌異 地方誌 拜託 委託 寄託 信託 託付 囑託 託夢 重託 請託 \
    樸素 質樸 淳樸 古樸 樸實 簡樸 純樸 樸拙 \
    周杰倫 林俊傑 輕鬆 放鬆 鬆開 寬鬆 鬆綁 鬆手 蓬鬆 疏鬆 鬆口 鬆懈 鬆弛 肉鬆 鬆了 鬆餅 鬆散 \
    老闆 橋樑 棟樑 鼻樑 餘音繞樑 樑上 \
    旅遊 遊戲 遊子 遊樂 漫遊 夢遊 遨遊 郊遊 雲遊 遊行 遊園 出遊 同遊 遊客 遠遊 周遊 神遊 遊蕩 遊覽 遊記 導遊 春遊 夜遊 遊歷 逍遙遊 環遊 巡遊 遊魂 遊民 遊牧 西遊 遊蹤 遊艇 遊俠 遊人 遊走 舊地重遊 重遊 優遊 遊玩 秋遊 冬遊 遊吟 遊街 遊仙 遊輪 遊說 \
    精緻 別緻 雅緻 細緻 標緻 景緻 緻密 \
    規範 模範 示範 典範 範圍 範例 風範 師範 防範 就範 範本 \
    手錶 鐘錶 懷錶 錶店 秒錶 名錶 稻穀 五穀 穀物 穀倉 布穀 穀雨 \
    開闢 精闢 闢謠 憂鬱 鬱悶 抑鬱 沉鬱 鬱金香 蔥鬱 鬱鬱 鬱結 鬱積 陰鬱 鬍子 鬍鬚 鬍渣 \
    瀋陽 鍾愛 鍾情 鍾意 鍾馗 鍾靈 情有獨鍾 老態龍鍾 鍾山 \
    沖繩 沖洗 沖刷 沖淡 沖走 沖涼 沖天 沖茶 沖泡 日曆 月曆 農曆 年曆 檯曆 舊曆 西曆 公曆 曆法 掛曆 黃曆 陰曆 陽曆 \
    譁然 飯糰 酒罈 罈子 品嚐 嚐嚐 淺嚐 儘管 儘量 儘快 儘早 儘可能 儘情 瀰漫 叮噹 噹噹 鈴兒響叮噹 噁心 下襬 裙襬 白朮 \
    詞彙 彙編 字彙 語彙 抽籤 書籤 標籤 籤詩 上上籤 籤文 縴夫 心臟 五臟 內臟 肝臟 臟腑 甦醒 復甦 收穫 贊助 贊成 贊同 奇蹟 古蹟 事蹟 神蹟 項鍊 鍛鍊 \
    眼鏡 丰采 丰姿 丰韻 丰子愷 丰神 老么 么妹 么兒 么女 祕密 神祕 祕境 奧祕 隱祕 崑崙 佈滿 遍佈 散佈 分佈 佈置 佈局 佈道 \
    傢俱 傢伙 傢私 昇華 旭日東昇 昇平 歌舞昇平 注視 註定 註冊 註解 備註 命中註定 傭人 僱傭 盪漾 飄盪 晃盪 盪鞦韆 滌盪 \
    鬧鐘 煙囪 仇讎 白天鵝 羅馬 囉嗦 囉唆 嘍囉 迴腸蕩氣 蕩氣迴腸 百轉千迴 迴夢 夢迴 千迴百轉 縈繞 輓歌 輓聯 絃樂 管絃 體面 讚頌 嚮往 嚮導 影響 \
    儘是 不盡 剋星 相剋 剋扣 困難 睏倦 睏了 犯睏 餵養 嚥下 哽咽 吞嚥 背著 揹包 揹負 台灣 舞台 電台 月台 陽台 台北 台中 台南 台東 天台 台語 吧台 平台 台階 亭台 樓台 燭台 窗台 灶台 台詞 台風";

/// Characters that Japanese uses as well, so that they do not prove a text to be Chinese.
const ALSO_JAPANESE: &str = "\
    万与丑丸乃乱了争云亘什他会佑体余侠俣修克党内写冬凄准凶出制剥励匡区医千升卜占却厄厘厨厩参叉双叙只台叶号吃合吊后向周咽哲唇喜嘘嘱回困国坤堕堤壮\
    声夫奥娘学宝家寝寸寿将尺尽局届属屡岩岳峡峰布干幸庄床庵弥弦当彦征径御志念怜恋恒悦惨愈戚扉才托抵担拐挟挽据捻掴携擦数斗断旗旧昼晋晒曳朱朴机条来\
    杯松板枢栖栗核桧梁楼横欣欧欲残殴汲没注浅涌涛淀温湾湿溜滞演潜灯炉点熔状独狭狸猪猫献珍球琉画症痴盗真着砺碍礼祷禄禅秋秘称税窃端筋筑箪系累群考肴\
    胆背胡脚脱致芦茎莱菱葱蒋蒙蓑蔑薮薯藤虚虫蚕蛎蛮蝉衆表装裏触誉谷践踊躯辞迩遥郁酸采里随雇静面麦麻黄";
/// Characters that only Japanese writes this way.
const ONLY_JAPANESE: &str = "両円処剣労効勧単厳収団図圧塩壊売壌壱実専対応徳悪戦戯払択拝拡挙摂変桜桟検楽様権歓歩歳歴毎気沢浄済渇渋満滝焼犠獣発県総緑縁縄\
    絵継続聴脳臓荘蔵薬覚観覧訳証読譲豊賛転軽辺遅郷酔釈鉄鉱銭錬関闘陥険隠雑霊頼顕駅駆騒験髄鶏黒齢竜亀仏伝価仮峠辻込畑榊笹働匂栃凪\
    枠塀姫巻帯庁広廃弾従徴恵戸拠捜掲挿揺斎斉暁暦桑栄巌渓猟瀬瓶砕穂穏窓粋糸経継縦繊聡脇舎芸茘蛍蝋褒謡譜浜遡頬顔髪麺黙麹歯塁塚壷奨";

struct Tables {
    chars: HashMap<char, char>,
    words: HashMap<Vec<char>, Vec<char>>,
    longest: usize,
    back: HashMap<char, char>,
    shared: HashSet<char>,
    japanese: HashSet<char>,
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let plain = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<Vec<char>>();
    let usual: Vec<(char, char)> = plain(USUAL).chunks(2).map(|p| (p[0], p[1])).collect();
    let mut chars: HashMap<char, char> = usual.iter().copied().filter(|(a, b)| a != b).collect();
    let mut choices: HashMap<char, Vec<char>> = HashMap::new();
    for (from, to) in fold_table() {
        choices.entry(to).or_default().push(from);
    }
    for (to, from) in choices {
        if from.len() == 1 && !STAYS.contains(to) {
            chars.entry(to).or_insert(from[0]);
        }
    }
    let mut back: HashMap<char, char> = fold_table().collect();
    back.extend(usual.iter().filter(|(a, b)| a != b).map(|&(a, b)| (b, a)));
    back.extend([('鍾', '钟'), ('瀋', '沈'), ('囉', '啰'), ('藉', '借'), ('彷', '仿'), ('著', '着')]);
    let words: HashMap<Vec<char>, Vec<char>> = WORDS
        .split_whitespace()
        .map(|w| (w.chars().map(|c| *back.get(&c).unwrap_or(&c)).collect(), w.chars().collect()))
        .chain([("想象".chars().collect(), "想像".chars().collect())])
        .collect();
    let longest = words.keys().map(Vec::len).max().unwrap_or(1);
    Tables { chars, longest, words, back, shared: ALSO_JAPANESE.chars().collect(), japanese: ONLY_JAPANESE.chars().collect() }
});

/// Characters of both scripts. They only change inside one of the words above.
const STAYS: &str = "丸乃什仄他伙佑余佛佩修克冬凶出划制剿匡千升卜占厄叉吁吃吊向周咱咽哄哲唇喂喜噪困圬址坤堤夫奸姜它家寸尺岳巢布幸床庵弦征徊\
    御德志念恤愈戚戮扉才托扣拐拔拚拜挽捻揭擦收效旗曦曳朱朴朵杆杠杯松板栗核梁槁欣欲步殷毋每污汲沾泄注游溜溪演炮焊焰熔犁狸珍球琅琉\
    症痱痴瘦真碎碰磷祆秋秘稻穗窗端筋粹粽累群考肴胄背胡腌致苟范菱蓑蔑薯藏藤蜷表谷辟迢郁迤仂扦隳襁箅跖筱筇淀酸醉陷雇雕霉髓黑刮峰丰了仿你只台合回娘局\
    岩干抵斗泛漓系舍蒙采面麻卷";

fn is_kana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fa}')
}

fn is_han(c: char) -> bool {
    matches!(c, '\u{4e00}'..='\u{9fff}')
}

fn simplified_only(c: char) -> bool {
    let t = &*TABLES;
    t.chars.contains_key(&c) && !t.back.contains_key(&c) && !t.shared.contains(&c)
}

/// What the texts of one album, or of one page, are written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    /// Every Chinese text of it is converted.
    Simplified,
    /// Traditional with single simplified titles among them: only those are converted.
    Mixed,
    /// Traditional Chinese, Japanese or no Chinese at all.
    Other,
}

impl Script {
    pub fn of<'a>(texts: impl IntoIterator<Item = &'a str>) -> Script {
        let t = &*TABLES;
        let (mut with_han, mut with_kana, mut simplified, mut traditional, mut japanese) = (0usize, 0usize, 0usize, 0usize, 0usize);
        for text in texts {
            let kana = text.chars().any(is_kana);
            with_kana += kana as usize;
            if kana || !text.chars().any(is_han) {
                continue;
            }
            with_han += 1;
            simplified += text.chars().any(simplified_only) as usize;
            japanese += text.chars().any(|c| t.japanese.contains(&c)) as usize;
            traditional += text.chars().any(|c| t.back.contains_key(&c) && !t.chars.contains_key(&c) && !t.japanese.contains(&c)) as usize;
        }
        // One Japanese song on a Chinese album is common; a Japanese album has many of them
        if with_kana * 3 > with_han || japanese > simplified {
            return Script::Other;
        }
        match (simplified, traditional) {
            (0, 0) if with_han >= 5 && with_kana == 0 && japanese == 0 => Script::Simplified,
            (0, _) => Script::Other,
            (s, t) if s >= t => Script::Simplified,
            _ => Script::Mixed,
        }
    }

    pub fn converts(self, text: &str) -> bool {
        !text.chars().any(|c| is_kana(c) || TABLES.japanese.contains(&c))
            && match self {
                Script::Simplified => true,
                Script::Mixed => text.chars().any(simplified_only),
                Script::Other => false,
            }
    }

    pub fn text(self, text: &str) -> String {
        if self.converts(text) { to_traditional(text) } else { text.to_string() }
    }

    /// For the name of a person or a band.
    pub fn name(self, name: &str) -> String {
        let written = if self.converts(name) { name_to_traditional(name) } else { name.to_string() };
        // Shops that convert on their own get this one wrong
        written.replace("周傑倫", "周杰倫")
    }
}

/// Converts whatever is simplified in it, word by word. Ask `Script` first whether it is Chinese.
pub fn to_traditional(text: &str) -> String {
    let t = &*TABLES;
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    'next: while i < chars.len() {
        for n in (2..=t.longest.min(chars.len() - i)).rev() {
            if let Some(word) = t.words.get(&chars[i..i + n]) {
                out.extend(word);
                i += n;
                continue 'next;
            }
        }
        out.push(if surname_yu(&chars, i) { '于' } else { *t.chars.get(&chars[i]).unwrap_or(&chars[i]) });
        i += 1;
    }
    out
}

/// 于 at the start of two or three characters on their own, as in "(于魁智,李胜素)", is a surname.
fn surname_yu(chars: &[char], i: usize) -> bool {
    chars[i] == '于'
        && i > 0
        && !is_han(chars[i - 1])
        && chars.get(i + 1).is_some_and(|c| *c != '是')
        && (2..=3).contains(&chars[i..].iter().take_while(|c| is_han(**c)).count())
}

/// The same text as it is written in mainland China, to search for it there.
pub fn to_simplified(text: &str) -> String {
    // These are words of their own, not other forms of 他, 你, 它 and 借
    text.chars().map(|c| if "她妳您牠祂藉".contains(c) { c } else { *TABLES.back.get(&c).unwrap_or(&c) }).collect()
}

/// A title and a name in both ways to write them, the given one first; one if they do not differ.
pub fn both_scripts_of(title: &str, name: &str) -> Vec<(String, String)> {
    let given = (title.to_string(), name.to_string());
    if [title, name].iter().any(|s| s.chars().any(|c| is_kana(c) || TABLES.japanese.contains(&c))) {
        return vec![given];
    }
    // Only what is simplified, for 后 and the like may already be right
    let has_simplified = |s: &str| s.chars().any(simplified_only);
    let simplified = (to_simplified(title), to_simplified(name));
    let all = simplified == given;
    let traditional = (
        if all || has_simplified(title) { to_traditional(title) } else { given.0.clone() },
        if all || has_simplified(name) { name_to_traditional(name) } else { given.1.clone() },
    );
    if simplified == traditional {
        vec![given]
    } else if all {
        vec![simplified, traditional]
    } else {
        vec![traditional, simplified]
    }
}

pub fn both_scripts(text: &str) -> Vec<String> {
    both_scripts_of(text, "").into_iter().map(|(t, _)| t).collect()
}

/// A phrase for a MusicBrainz query that finds the text in either script with one request.
pub fn either_phrase(text: &str) -> String {
    phrases(both_scripts(&text.replace('"', "")))
}

/// Like `either_phrase`, for the name of a person or a band.
pub fn either_name(name: &str) -> String {
    phrases(both_scripts_of("", &name.replace('"', "")).into_iter().map(|(_, n)| n).collect())
}

fn phrases(all: Vec<String>) -> String {
    let quoted: Vec<String> = all.iter().map(|t| format!("\"{t}\"")).collect();
    if quoted.len() == 1 { quoted.concat() } else { format!("({})", quoted.join(" OR ")) }
}

/// Surnames that keep or have a spelling of their own.
/// Puts the Simplified and the Traditional spelling of a name in the same place of a sorted list.
pub fn name_sort_key(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    if lower.chars().any(simplified_only) { name_to_traditional(&lower) } else { lower }
}

const SURNAMES: &str = "钟鍾于于后后丑丑游游涂涂几几咸咸";

pub fn name_to_traditional(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let han = chars.iter().filter(|c| is_han(**c)).count();
    let mut out: Vec<char> = to_traditional(name).chars().collect();
    if out.len() != chars.len() {
        return out.into_iter().collect();
    }
    // Several people may be named at once
    for (i, c) in chars.iter().enumerate() {
        let first = i == 0 || !is_han(chars[i - 1]);
        let length = chars[i..].iter().take_while(|c| is_han(**c)).count();
        if first && (2..=4).contains(&length) {
            let own: Vec<char> = SURNAMES.chars().collect();
            if let Some(pair) = own.chunks(2).find(|p| p[0] == *c) {
                out[i] = pair[1];
            }
            for k in i..i + length {
                match (chars[k], out[k]) {
                    ('发', _) => out[k] = '發',
                    ('筑', _) => out[k] = '筑',
                    ('苏', _) => out[k] = '蘇',
                    _ => {}
                }
            }
        }
        // 里 in a name is hardly ever "inside"
        if *c == '里' && han <= 12 {
            out[i] = '里';
        }
    }
    out.into_iter().collect()
}

/// How names and titles are already spelled in the library, by their folded form.
#[derive(Debug, Clone, Default)]
pub struct Spellings(HashMap<String, String>);

impl Spellings {
    /// Spellings that are simplified themselves are left out; the first of several is kept.
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut known = HashMap::new();
        for name in names {
            let name = name.trim();
            if name.chars().filter(|c| is_han(*c)).count() >= 2 && !name.chars().any(simplified_only) && (to_traditional(name) == name || name_to_traditional(name) == name) {
                known.entry(fold_han(name)).or_insert_with(|| name.to_string());
            }
        }
        Spellings(known)
    }

    /// Takes over what `other` knows in addition.
    pub fn with(mut self, other: Spellings) -> Self {
        for (key, name) in other.0 {
            self.0.entry(key).or_insert(name);
        }
        self
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(&fold_han(name.trim())).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_decide_between_several_characters() {
        for (from, to) in [
            ("白发魔女传", "白髮魔女傳"), ("发如雪", "髮如雪"), ("出发", "出發"), ("皇后与梦想", "皇后與夢想"), ("以后的以后", "以後的以後"),
            ("千里之外", "千里之外"), ("在梦里", "在夢裡"), ("台风", "台風"), ("我是一只小小鸟", "我是一隻小小鳥"), ("只有你", "只有你"),
            ("干杯", "乾杯"), ("能干", "能幹"), ("干涉", "干涉"), ("关系", "關係"), ("星期一", "星期一"), ("一周", "一週"), ("周末", "週末"),
            ("复杂", "複雜"), ("恢复", "恢復"), ("云游四海", "雲遊四海"), ("漫游", "漫遊"), ("游泳", "游泳"), ("面包", "麵包"), ("面对面", "面對面"),
            ("头发乱了", "頭髮亂了"), ("钟爱", "鍾愛"), ("钟声", "鐘聲"), ("为什么", "為什麼"), ("茶几", "茶几"), ("几分之几", "幾分之幾"),
            ("录音制作", "錄音製作"), ("制度", "制度"), ("天空的颜色 (Live)", "天空的顏色 (Live)"), ("内在美", "內在美"), ("沈阳", "瀋陽"), ("北仑", "北侖"), ("想象之中", "想像之中"), ("大象", "大象"), ("仿佛", "彷彿"), ("哈啰", "哈囉"), ("看着我", "看著我"), ("听说", "聽說"),
        ] {
            assert_eq!(to_traditional(from), to, "{from}");
        }
    }

    #[test]
    fn names_keep_their_own_characters() {
        for (from, to) in [
            ("钟镇涛", "鍾鎮濤"), ("周杰伦", "周杰倫"), ("林俊杰", "林俊傑"), ("范玮琪", "范瑋琪"), ("于台烟", "于台煙"), ("余天", "余天"),
            ("游鸿明", "游鴻明"), ("万芳", "萬芳"), ("叶倩文", "葉倩文"), ("许茹芸", "許茹芸"), ("刘德华 / 张学友", "劉德華 / 張學友"), ("郭金发", "郭金發"),
            ("姜育恒", "姜育恆"), ("沈文程", "沈文程"), ("岳云鹏", "岳雲鵬"), ("里昂交响乐团", "里昂交響樂團"),
        ] {
            assert_eq!(name_to_traditional(from), to, "{from}");
        }
    }

    #[test]
    fn traditional_and_foreign_text_is_left_alone() {
        let whole = |all: &[&str]| all.iter().map(|t| Script::of(all.iter().copied()).text(t)).collect::<Vec<_>>();
        for all in [
            vec!["国境の南", "恋におちて", "声", "会いたい"],
            vec!["桜", "駅", "国"],
            vec!["余韻", "松山", "皇后大道東", "千里之外", "范曉萱"],
            vec!["Love Story", "사랑", "1987"],
            vec!["国"],
        ] {
            assert_eq!(whole(&all), all);
        }
        assert_eq!(whole(&["回家", "国歌", "会", "台北", "一声"]), ["回家", "國歌", "會", "台北", "一聲"]);
        assert_eq!(whole(&["范特西", "爱在西元前", "声"]), ["范特西", "愛在西元前", "聲"]);
        assert_eq!(whole(&["爱你", "发现", "说谎", "ありがとう"]), ["愛你", "發現", "說謊", "ありがとう"]);
        assert_eq!(Script::Other.name("周傑倫 & 費玉清"), "周杰倫 & 費玉清");
        // One simplified title among traditional ones
        assert_eq!(whole(&["松樹", "愛情", "余生說", "说爱"]), ["松樹", "愛情", "余生說", "說愛"]);
    }

    #[test]
    fn both_scripts_are_searched() {
        assert_eq!(both_scripts("雙生火焰"), ["雙生火焰", "双生火焰"]);
        assert_eq!(both_scripts("双生火焰 刘德华"), ["双生火焰 刘德华", "雙生火焰 劉德華"]);
        assert_eq!(both_scripts("她說"), ["她說", "她说"]);
        assert_eq!(both_scripts_of("頭髮", "钟镇涛"), [("頭髮".into(), "鍾鎮濤".into()), ("头发".into(), "钟镇涛".to_string())]);
        assert_eq!(either_phrase("雙生火焰"), "(\"雙生火焰\" OR \"双生火焰\")");
        assert_eq!(either_name("钟镇涛"), "(\"钟镇涛\" OR \"鍾鎮濤\")");
        assert_eq!(either_phrase("Love"), "\"Love\"");
        for same in ["天空", "Love", "桜の時", "夜に駆ける"] {
            assert_eq!(both_scripts(same), [same]);
        }
    }

    #[test]
    fn a_known_spelling_is_found_from_any_script() {
        let known = Spellings::new(["刘德华", "劉德華", "呂國樑", "Adele"]);
        assert_eq!(known.get("刘德华"), Some("劉德華"));
        assert_eq!(known.get("吕国梁"), Some("呂國樑"));
        assert_eq!(known.get("Adele"), None);
    }

    /// `HAN_IN=file cargo test ... -- --ignored`: converts lines, to measure against a real library.
    #[test]
    #[ignore = "needs a file"]
    fn convert_file() {
        let Ok(path) = std::env::var("HAN_IN") else { return };
        let lines = std::fs::read_to_string(&path).unwrap();
        let out: Vec<String> = lines
            .lines()
            .map(|l| match l.split_once('\t') {
                Some(("n", s)) => name_to_traditional(s),
                Some((_, s)) => to_traditional(s),
                None => String::new(),
            })
            .collect();
        std::fs::write(format!("{path}.out"), out.join("\n")).unwrap();
    }
}
