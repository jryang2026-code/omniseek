param(
    [string]$OutDir = (Join-Path $PSScriptRoot "corpus")
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.IO.Compression.FileSystem

if (Test-Path $OutDir) { Remove-Item -Recurse -Force $OutDir }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
New-Item -ItemType Directory -Force -Path "$OutDir\WeChat Files\FileStorage" | Out-Null

function Escape-Xml([string]$s) {
    return [System.Security.SecurityElement]::Escape($s)
}

function New-ZipFromMap([string]$ZipPath, [hashtable]$Files) {
    if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
    $fs = [System.IO.File]::Create($ZipPath)
    $zip = New-Object System.IO.Compression.ZipArchive($fs, [System.IO.Compression.ZipArchiveMode]::Create)
    foreach ($k in $Files.Keys) {
        $entry = $zip.CreateEntry($k)
        $sw = New-Object System.IO.StreamWriter($entry.Open(), (New-Object System.Text.UTF8Encoding($false)))
        $sw.Write($Files[$k])
        $sw.Dispose()
    }
    $zip.Dispose()
    $fs.Dispose()
}

function New-Docx([string]$Path, [string[]]$Paragraphs) {
    $body = ($Paragraphs | ForEach-Object { "<w:p><w:r><w:t>$(Escape-Xml $_)</w:t></w:r></w:p>" }) -join ""
    $docXml = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>$body</w:body>
</w:document>
"@
    $ctXml = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>
"@
    $relsXml = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>
"@
    New-ZipFromMap $Path @{
        "[Content_Types].xml" = $ctXml
        "_rels/.rels" = $relsXml
        "word/document.xml" = $docXml
    }
}

function New-Xlsx([string]$Path, [string]$SheetName, [object[][]]$Rows) {
    $rowsXml = ""
    $rIdx = 1
    foreach ($row in $Rows) {
        $cells = ""
        $cIdx = 0
        foreach ($val in $row) {
            $col = [char]([int][char]'A' + $cIdx)
            $ref = "$col$rIdx"
            if ($val -is [int] -or $val -is [double]) {
                $cells += "<c r=`"$ref`"><v>$val</v></c>"
            } else {
                $cells += "<c r=`"$ref`" t=`"inlineStr`"><is><t>$(Escape-Xml ([string]$val))</t></is></c>"
            }
            $cIdx++
        }
        $rowsXml += "<row r=`"$rIdx`">$cells</row>"
        $rIdx++
    }
    $sheetXml = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>$rowsXml</sheetData>
</worksheet>
"@
    $wbXml = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="$(Escape-Xml $SheetName)" sheetId="1" r:id="rId1"/></sheets>
</workbook>
"@
    $wbRels = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>
"@
    $relsXml = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>
"@
    $ctXml = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>
"@
    New-ZipFromMap $Path @{
        "[Content_Types].xml" = $ctXml
        "_rels/.rels" = $relsXml
        "xl/workbook.xml" = $wbXml
        "xl/_rels/workbook.xml.rels" = $wbRels
        "xl/worksheets/sheet1.xml" = $sheetXml
    }
}

function New-Pptx([string]$Path, [string[][]]$Slides) {
    $map = @{}
    $overrides = ""
    $i = 1
    foreach ($slideLines in $Slides) {
        $tx = ($slideLines | ForEach-Object { "<a:p><a:r><a:t>$(Escape-Xml $_)</a:t></a:r></a:p>" }) -join ""
        $slideXml = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:sp><p:txBody><a:bodyPr/>$tx</p:txBody></p:sp></p:spTree></p:cSld>
</p:sld>
"@
        $map["ppt/slides/slide$i.xml"] = $slideXml
        $overrides += "<Override PartName=`"/ppt/slides/slide$i.xml`" ContentType=`"application/vnd.openxmlformats-officedocument.presentationml.slide+xml`"/>"
        $i++
    }
    $map["[Content_Types].xml"] = @"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
  $overrides
</Types>
"@
    New-ZipFromMap $Path $map
}

function New-TextPdf([string]$Path, [string[]]$Lines) {
    # Minimal valid PDF with ASCII text layer
    $textOps = "BT /F1 14 Tf 50 760 Td 22 TL "
    foreach ($line in $Lines) {
        $esc = $line.Replace('\','\\').Replace('(','\(').Replace(')','\)')
        $textOps += "($esc) Tj T* "
    }
    $textOps += "ET"
    $enc = [System.Text.Encoding]::ASCII
    $streamBytes = $enc.GetBytes($textOps)
    $sb = New-Object System.Text.StringBuilder
    $offsets = @()
    [void]$sb.Append("%PDF-1.4`n")
    $objs = @(
        "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj`n",
        "2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj`n",
        "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj`n",
        "4 0 obj << /Length $($streamBytes.Length) >> stream`n$textOps`nendstream endobj`n",
        "5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj`n"
    )
    foreach ($o in $objs) {
        $offsets += $sb.Length
        [void]$sb.Append($o)
    }
    $xrefPos = $sb.Length
    [void]$sb.Append("xref`n0 $($objs.Count + 1)`n0000000000 65535 f `n")
    foreach ($off in $offsets) {
        [void]$sb.Append(("{0:D10} 00000 n `n" -f $off))
    }
    [void]$sb.Append("trailer << /Size $($objs.Count + 1) /Root 1 0 R >>`nstartxref`n$xrefPos`n%%EOF`n")
    [System.IO.File]::WriteAllBytes($Path, $enc.GetBytes($sb.ToString()))
}

function New-ImageBasedPdf([string]$PdfPath, [string]$JpgPath, [int]$W, [int]$H) {
    # Scanned/Image-only PDF: ZERO text objects! Only an embedded DCTDecode JPEG image!
    $jpg = [System.IO.File]::ReadAllBytes($JpgPath)
    $ms = New-Object System.IO.MemoryStream
    $enc = [System.Text.Encoding]::ASCII
    function WriteStr($s) { $b = $enc.GetBytes($s); $ms.Write($b, 0, $b.Length) }
    WriteStr "%PDF-1.4`n"
    $offsets = @()
    $offsets += $ms.Position; WriteStr "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj`n"
    $offsets += $ms.Position; WriteStr "2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj`n"
    $offsets += $ms.Position; WriteStr "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 $W $H] /Contents 4 0 R /Resources << /XObject << /Im0 5 0 R >> >> >> endobj`n"
    $content = "q $W 0 0 $H 0 0 cm /Im0 Do Q"
    $offsets += $ms.Position; WriteStr "4 0 obj << /Length $($content.Length) >> stream`n$content`nendstream endobj`n"
    $offsets += $ms.Position; WriteStr "5 0 obj << /Type /XObject /Subtype /Image /Width $W /Height $H /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length $($jpg.Length) >> stream`n"
    $ms.Write($jpg, 0, $jpg.Length)
    WriteStr "`nendstream endobj`n"
    $xrefPos = $ms.Position
    WriteStr "xref`n0 6`n0000000000 65535 f `n"
    foreach ($off in $offsets) { WriteStr ("{0:D10} 00000 n `n" -f $off) }
    WriteStr "trailer << /Size 6 /Root 1 0 R >>`nstartxref`n$xrefPos`n%%EOF`n"
    [System.IO.File]::WriteAllBytes($PdfPath, $ms.ToArray())
    $ms.Dispose()
}

function Draw-CardImage([string]$OutPath, [string]$Title, [string[]]$Lines, [bool]$WithBarChart, [System.Drawing.Imaging.ImageFormat]$Fmt) {
    $bmp = New-Object System.Drawing.Bitmap(900, 620)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
    $g.Clear([System.Drawing.Color]::FromArgb(250, 252, 255))

    $headerBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(15, 23, 42))
    $g.FillRectangle($headerBrush, 0, 0, 900, 88)
    $titleFont = New-Object System.Drawing.Font("Microsoft YaHei", 24, [System.Drawing.FontStyle]::Bold)
    $bodyFont = New-Object System.Drawing.Font("Microsoft YaHei", 16)
    $whiteBrush = [System.Drawing.Brushes]::White
    $darkBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(30, 41, 59))
    $g.DrawString($Title, $titleFont, $whiteBrush, 36, 22)

    $y = 115
    foreach ($l in $Lines) {
        $g.DrawString($l, $bodyFont, $darkBrush, 36, $y)
        $y += 38
    }

    if ($WithBarChart) {
        $bars = @(
            @{ Label="Q1 华东"; Val=140; Color=[System.Drawing.Color]::FromArgb(56, 189, 248) },
            @{ Label="Q2 华南"; Val=195; Color=[System.Drawing.Color]::FromArgb(14, 165, 233) },
            @{ Label="Q3 出海"; Val=280; Color=[System.Drawing.Color]::FromArgb(37, 99, 235) },
            @{ Label="Q4 预计"; Val=320; Color=[System.Drawing.Color]::FromArgb(16, 185, 129) }
        )
        $bx = 80
        $baseY = 560
        $smallFont = New-Object System.Drawing.Font("Microsoft YaHei", 13)
        foreach ($b in $bars) {
            $br = New-Object System.Drawing.SolidBrush($b.Color)
            $g.FillRectangle($br, $bx, $baseY - $b.Val, 110, $b.Val)
            $g.DrawString($b.Label, $smallFont, $darkBrush, $bx + 8, $baseY + 10)
            $bx += 180
        }
    }

    $bmp.Save($OutPath, $Fmt)
    $g.Dispose()
    $bmp.Dispose()
}

# 1. Word (.docx) - Supply chain & legal contract (semantic test: "违约赔偿" / "供货延迟")
New-Docx "$OutDir\2026年度供应商合作框架协议.docx" @(
    "甲方：星河智能科技有限公司",
    "乙方：江南精密制造有限公司",
    "第三条 交付与履约保障：乙方应严格按照采购订单约定日期交付核心传感器模组。",
    "若发生供货延期超过七个工作日，乙方需按该批次货款总额的千分之五每日支付违约金，累计最高不超过合同总金额的15%。",
    "第四条 保密义务：双方对技术图纸、BOM成本清单及报价单负有五年保密责任。合同编号：HT-2026-0891。"
)

# 2. Word (.docx) - Travel & reimbursement policy (semantic test: "出差住宿报销标准")
New-Docx "$OutDir\员工差旅与费用管理制度_v3.docx" @(
    "2026年公司差旅费报销细则",
    "一线城市（北京、上海、深圳、广州）酒店住宿上限为每晚 650 元人民币；新一线城市为每晚 450 元。",
    "高铁优先预订二等座，飞行时间超过四小时可申请经济舱全价票。所有发票须在返程后 15 个自然日内提交至财务系统审核。",
    "跨部门团建餐费标准为人均 200 元，需提前经部门负责人审批。"
)

# 3. Excel (.xlsx) - Q3 Budget & Department Expense Table
New-Xlsx "$OutDir\2026_Q3_研发与市场预算明细.xlsx" "Q3预算汇总" @(
    @("部门", "预算科目", "Q3核定金额(万元)", "负责人", "备注"),
    @("AI算法组", "本地模型算力与测试机采购", 48.5, "林志远", "含轻薄本兼容性测试集群"),
    @("海外增长部", "东南亚TikTok广告投放", 120.0, "陈思琪", "出海定价策略配套拉新"),
    @("客户成功部", "企业大客户续费补贴", 26.8, "王建国", "重点维护年度SaaS老客户"),
    @("行政人事部", "秋季校园招聘与内推奖金", 35.0, "赵敏", "目标入职18名应届工程师")
)

# 4. Excel (.xlsx) - Inventory & SKU Price Sheet
New-Xlsx "$OutDir\仓库SKU库存与成本台账_202611.xlsx" "现货库存" @(
    @("SKU编码", "商品名称", "仓库", "可用库存", "采购单价(元)"),
    @("SKU-9921", "超薄氮化镓65W充电头", "深圳龙岗仓", 3420, 42.5),
    @("SKU-9928", "碳纤维折叠笔记本支架", "苏州工业园仓", 1280, 68.0),
    @("SKU-9945", "静音蓝牙双模办公鼠标", "深圳龙岗仓", 5100, 31.2)
)

# 5. PowerPoint (.pptx) - Overseas Pricing Strategy Deck (intentionally vague filename!)
New-Pptx "$OutDir\战略复盘_终版_0918.pptx" @(
    @("2026 海外市场扩张与阶梯定价方案", "面向北美与东南亚中小企业的 SaaS 订阅改造"),
    @("核心降本增效举措", "将云端按量推理迁移至客户端本地轻量量化模型，单用户月均推理成本从 1.8 美元降至 0.05 美元"),
    @("定价分层设计", "个人版永久免费 + 专业版 19 美元/年 + 团队版 8 美元/席位/月，首月免费试用")
)

# 6. PowerPoint (.pptx) - Product Architecture Review
New-Pptx "$OutDir\周会汇报_v2.pptx" @(
    @("本地搜索引擎三层架构演进", "L0 NTFS MFT 毫秒文件名 + L1 Tantivy 全文倒排 + L2 微信 WeMM 全模态向量"),
    @("轻薄本内存优化指标", "常驻内存低于 100MB，推理进程闲置 3 分钟自动休眠归零")
)

# 7. Text PDF (.pdf) - Server Error Runbook
New-TextPdf "$OutDir\Gateway_Incident_Runbook.pdf" @(
    "Production API Gateway Incident Runbook 2026",
    "Error Code: ERR_0x8004_UPSTREAM_TIMEOUT",
    "Root Cause: Connection pool exhaustion under sudden burst traffic.",
    "Mitigation: Increase max_idle_conns to 256 and enable circuit breaker fallback."
)

# 8. Scanned IMAGE-ONLY PDF (.pdf) - ZERO text layer! Only visual scanned invoice/receipt!
$tmpScanJpg = "$env:TEMP\scanned_invoice_page.jpg"
Draw-CardImage $tmpScanJpg "电子增值税普通发票（扫描存档件）" @(
    "发票代码：044032600111   发票号码：88392014",
    "开票日期：2026年11月28日",
    "购买方：星河智能科技有限公司",
    "货物或应税劳务名称：*信息技术服务* 云服务器年度托管费",
    "价税合计（小写）：￥18,600.00 元",
    "备注：杭州阿里云数据中心 2026年度续费结算凭证"
) $false ([System.Drawing.Imaging.ImageFormat]::Jpeg)
New-ImageBasedPdf "$OutDir\scan_20261128_004.pdf" $tmpScanJpg 900 620
Remove-Item $tmpScanJpg -Force

# 9. PNG Chart Screenshot (in WeChat Files!) - Intentionally meaningless WeChat filename!
Draw-CardImage "$OutDir\WeChat Files\FileStorage\wx_img_7749201.png" "2026 季度营收增长柱状图（内部数据）" @(
    "Q3 海外业务营收同比暴涨 145%，成为年度第一增长引擎",
    "核心品类：本地办公效率工具订阅与企业私有化授权"
) $true ([System.Drawing.Imaging.ImageFormat]::Png)

# 10. PNG Visual Photo (if Tencent WeMM repo asset exists locally, copy it; otherwise draw a fallback test photo)
$bunnyAsset = Join-Path (Split-Path $PSScriptRoot -Parent) "vendor\WeMM-Embedding\assets\bunny.jpg"
if (Test-Path $bunnyAsset) {
    Copy-Item $bunnyAsset "$OutDir\IMG_20261201_park.jpg" -Force
} else {
    Draw-CardImage "$OutDir\IMG_20261201_park.jpg" "公园草地摄影样本" @(
        "晴朗午后的绿色草地与白色兔子"
    ) $false ([System.Drawing.Imaging.ImageFormat]::Jpeg)
}

# 11. Markdown technical notes
Set-Content -Encoding UTF8 "$OutDir\个人读书笔记_番茄工作法.md" @"
# 高效专注与时间管理笔记
- 每天早上用 25 分钟番茄钟先攻克最难的架构设计任务。
- 下午集中处理邮件、微信消息和跨团队沟通，避免上下文频繁切换。
"@

Write-Output "CORPUS_GENERATED: $((Get-ChildItem -Recurse -File $OutDir).Count) files in $OutDir"
