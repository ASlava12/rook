"""Generate test files, never opens a user document."""
import sys
from pathlib import Path
import docx
import openpyxl
import xlsxwriter

folder = Path(sys.argv[1])
d = docx.Document()
d.add_heading("План проекта", 1)
p = d.add_paragraph("Запуск ")
p.add_run("в пятницу").bold = True
p.add_run("private-hidden").font.hidden = True
d.add_table(1,1).cell(0,0).text = 'Таблица & текст'
d.save(folder / 'brief.docx')

book = openpyxl.Workbook()
sheet = book.active
sheet.title = 'Отчёт'
sheet['A1'] = 'Город'
sheet['B2'] = 'Казань'
sheet['C1'] = 'private-column'
sheet.column_dimensions['C'].hidden = True
sheet['A3'] = 'private-row'
sheet.row_dimensions[3].hidden = True
other = book.create_sheet('Второй')
other['XFD1000'] = 51
hidden = book.create_sheet('private-sheet')
hidden.sheet_state = 'veryHidden'
hidden['A1'] = 'private-value'
book.save(folder / 'inline.xlsx')

with xlsxwriter.Workbook(folder / 'shared.xlsx') as book:
    sheet = book.add_worksheet('Data')
    sheet.write('A1', 'Сумма')
    sheet.write('A2', 17)
    sheet.write_formula('B2', '=A2*2', None, 34)
    sheet.write_url('C2', 'https://example.invalid/do-not-load', string='link')
