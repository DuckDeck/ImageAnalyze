<#
  Ollama 图片识别实验室
  此文件必须以 UTF-8 with BOM 保存，以兼容 Windows PowerShell 5.1。
  选择本地图片，调用本机 http://127.0.0.1:11434 的 qwen2.5vl:3b，
  显示可直接用于后续图片整理的结构化结果。
#>

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()

$script:LastResult = $null
$script:SelectedFile = $null

$schema = [ordered]@{
    type = 'object'
    properties = [ordered]@{
        title = @{ type = 'string'; description = '4-12 Chinese characters describing the image.' }
        suggested_filename = @{ type = 'string'; description = 'Safe descriptive filename stem without extension or path characters.' }
        category = @{ type = 'string'; enum = @('人物', '宠物', '风景', '建筑', '食物', '商品', '文档', '截图', '交通', '植物', '其他') }
        tags = @{ type = 'array'; items = @{ type = 'string' }; minItems = 1; maxItems = 8 }
        visible_text = @{ type = 'string'; description = 'Only clearly visible text. Use an empty string when none is visible.' }
        summary = @{ type = 'string'; description = 'One concise Chinese sentence about visible content only.' }
        confidence = @{ type = 'number'; minimum = 0; maximum = 1 }
    }
    required = @('title', 'suggested_filename', 'category', 'tags', 'visible_text', 'summary', 'confidence')
    additionalProperties = $false
}

$prompt = @'
分析这张图片的可见内容，用简体中文返回结果。
不要猜测人物身份、地点或拍摄时间；看不清的文字不要编造。
文件名应简洁、可读，不含扩展名、路径或以下字符：\ / : * ? " < > |。
严格按提供的 JSON Schema 返回，不要输出 Markdown。
'@

$form = New-Object System.Windows.Forms.Form
$form.Text = 'Ollama 图片识别实验室'
$form.StartPosition = 'CenterScreen'
$form.Size = New-Object System.Drawing.Size(1120, 760)
$form.MinimumSize = New-Object System.Drawing.Size(900, 620)
$form.BackColor = [System.Drawing.Color]::FromArgb(248, 249, 251)
$form.Font = New-Object System.Drawing.Font('Microsoft YaHei UI', 10)

$title = New-Object System.Windows.Forms.Label
$title.Text = '本地图片内容识别'
$title.Font = New-Object System.Drawing.Font('Microsoft YaHei UI', 18, [System.Drawing.FontStyle]::Bold)
$title.Location = New-Object System.Drawing.Point(24, 20)
$title.AutoSize = $true
$form.Controls.Add($title)

$subtitle = New-Object System.Windows.Forms.Label
$subtitle.Text = '模型：qwen2.5vl:3b  ·  图片只会发送给本机 Ollama，不会上传至网络'
$subtitle.ForeColor = [System.Drawing.Color]::FromArgb(84, 94, 112)
$subtitle.Location = New-Object System.Drawing.Point(26, 58)
$subtitle.AutoSize = $true
$form.Controls.Add($subtitle)

$selectButton = New-Object System.Windows.Forms.Button
$selectButton.Text = '选择图片'
$selectButton.Location = New-Object System.Drawing.Point(24, 96)
$selectButton.Size = New-Object System.Drawing.Size(120, 38)
$form.Controls.Add($selectButton)

$analyzeButton = New-Object System.Windows.Forms.Button
$analyzeButton.Text = '开始识别'
$analyzeButton.Location = New-Object System.Drawing.Point(152, 96)
$analyzeButton.Size = New-Object System.Drawing.Size(120, 38)
$analyzeButton.Enabled = $false
$form.Controls.Add($analyzeButton)

$saveButton = New-Object System.Windows.Forms.Button
$saveButton.Text = '保存 JSON'
$saveButton.Location = New-Object System.Drawing.Point(280, 96)
$saveButton.Size = New-Object System.Drawing.Size(120, 38)
$saveButton.Enabled = $false
$form.Controls.Add($saveButton)

$fileLabel = New-Object System.Windows.Forms.Label
$fileLabel.Text = '请先选择一张图片'
$fileLabel.Location = New-Object System.Drawing.Point(420, 105)
$fileLabel.Size = New-Object System.Drawing.Size(660, 24)
$fileLabel.AutoEllipsis = $true
$form.Controls.Add($fileLabel)

$preview = New-Object System.Windows.Forms.PictureBox
$preview.Location = New-Object System.Drawing.Point(24, 154)
$preview.Size = New-Object System.Drawing.Size(510, 540)
$preview.BorderStyle = 'FixedSingle'
$preview.BackColor = [System.Drawing.Color]::White
$preview.SizeMode = 'Zoom'
$form.Controls.Add($preview)

$resultBox = New-Object System.Windows.Forms.RichTextBox
$resultBox.Location = New-Object System.Drawing.Point(554, 154)
$resultBox.Size = New-Object System.Drawing.Size(530, 540)
$resultBox.Anchor = 'Top,Bottom,Left,Right'
$resultBox.BackColor = [System.Drawing.Color]::White
$resultBox.BorderStyle = 'FixedSingle'
$resultBox.ReadOnly = $true
$resultBox.Font = New-Object System.Drawing.Font('Cascadia Mono', 10)
$resultBox.Text = "识别结果会显示在这里。`n`n提示：首张图片会花一些时间加载模型；后续通常更快。"
$form.Controls.Add($resultBox)

$status = New-Object System.Windows.Forms.Label
$status.Text = '准备就绪'
$status.ForeColor = [System.Drawing.Color]::FromArgb(40, 108, 68)
$status.Location = New-Object System.Drawing.Point(24, 708)
$status.Size = New-Object System.Drawing.Size(1060, 24)
$status.Anchor = 'Bottom,Left,Right'
$form.Controls.Add($status)

function Set-PreviewImage([string]$path) {
    $stream = $null
    $source = $null
    try {
        $stream = [System.IO.File]::OpenRead($path)
        $source = [System.Drawing.Image]::FromStream($stream)
        $bitmap = New-Object System.Drawing.Bitmap($source)
        if ($preview.Image) { $preview.Image.Dispose() }
        $preview.Image = $bitmap
    } finally {
        if ($source) { $source.Dispose() }
        if ($stream) { $stream.Dispose() }
    }
}

$selectButton.Add_Click({
    $dialog = New-Object System.Windows.Forms.OpenFileDialog
    $dialog.Title = '选择要识别的图片'
    $dialog.Filter = '图片文件|*.jpg;*.jpeg;*.png;*.webp;*.bmp;*.gif|所有文件|*.*'
    $dialog.Multiselect = $false
    if ($dialog.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        try {
            Set-PreviewImage $dialog.FileName
            $script:SelectedFile = $dialog.FileName
            $fileLabel.Text = $dialog.FileName
            $analyzeButton.Enabled = $true
            $saveButton.Enabled = $false
            $script:LastResult = $null
            $resultBox.Text = '已选择图片。点击“开始识别”。'
            $status.Text = '图片已加载，准备识别。'
            $status.ForeColor = [System.Drawing.Color]::FromArgb(40, 108, 68)
        } catch {
            [System.Windows.Forms.MessageBox]::Show("无法读取图片：$($_.Exception.Message)", '读取失败', 'OK', 'Error') | Out-Null
        }
    }
})

$analyzeButton.Add_Click({
    if (-not $script:SelectedFile) { return }
    $analyzeButton.Enabled = $false
    $selectButton.Enabled = $false
    $status.Text = '正在由本地模型识别图片，请稍候…'
    $status.ForeColor = [System.Drawing.Color]::FromArgb(172, 94, 0)
    $form.UseWaitCursor = $true
    [System.Windows.Forms.Application]::DoEvents()

    try {
        $imageBytes = [System.IO.File]::ReadAllBytes($script:SelectedFile)
        $payload = [ordered]@{
            model = 'qwen2.5vl:3b'
            stream = $false
            format = $schema
            options = @{ temperature = 0 }
            messages = @(@{
                role = 'user'
                content = $prompt
                images = @([Convert]::ToBase64String($imageBytes))
            })
        }
        $response = Invoke-RestMethod -Method Post -Uri 'http://127.0.0.1:11434/api/chat' `
            -ContentType 'application/json; charset=utf-8' -Body ($payload | ConvertTo-Json -Depth 12 -Compress) `
            -TimeoutSec 300 -ErrorAction Stop
        $result = $response.message.content | ConvertFrom-Json -ErrorAction Stop
        $result.suggested_filename = ([string]$result.suggested_filename -replace '[\\/:*?"<>|\x00-\x1F]+', '-').Trim(' ', '.', '-')
        if ([string]::IsNullOrWhiteSpace($result.suggested_filename)) { $result.suggested_filename = '未命名图片' }
        $result | Add-Member -NotePropertyName source_file -NotePropertyValue $script:SelectedFile
        $result | Add-Member -NotePropertyName model -NotePropertyValue 'qwen2.5vl:3b'
        $script:LastResult = $result
        $resultBox.Text = $result | ConvertTo-Json -Depth 8
        $saveButton.Enabled = $true
        $status.Text = '识别完成。可以保存 JSON，或选择另一张图片继续测试。'
        $status.ForeColor = [System.Drawing.Color]::FromArgb(40, 108, 68)
    } catch {
        $resultBox.Text = "识别失败：`n$($_.Exception.Message)"
        $status.Text = '识别失败。请确认 Ollama 服务仍在运行。'
        $status.ForeColor = [System.Drawing.Color]::FromArgb(178, 34, 34)
        [System.Windows.Forms.MessageBox]::Show("无法完成识别：$($_.Exception.Message)", '识别失败', 'OK', 'Error') | Out-Null
    } finally {
        $form.UseWaitCursor = $false
        $selectButton.Enabled = $true
        $analyzeButton.Enabled = $true
    }
})

$saveButton.Add_Click({
    if (-not $script:LastResult) { return }
    $dialog = New-Object System.Windows.Forms.SaveFileDialog
    $dialog.Title = '保存识别结果'
    $dialog.Filter = 'JSON 文件|*.json'
    $dialog.FileName = "$($script:LastResult.suggested_filename).json"
    if ($dialog.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        [System.IO.File]::WriteAllText($dialog.FileName, ($script:LastResult | ConvertTo-Json -Depth 8), [System.Text.UTF8Encoding]::new($false))
        $status.Text = "已保存：$($dialog.FileName)"
    }
})

[void]$form.ShowDialog()
